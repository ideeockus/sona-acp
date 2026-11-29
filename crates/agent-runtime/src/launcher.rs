//! Where Pi runs: a container per Run, a sandbox later (D58, D82).

use async_trait::async_trait;
use control_plane_common::layout::WORKDIR;
use control_plane_common::{Error, Result};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::process::{Child, Command};

/// Everything a launcher needs to start Pi for one Run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunSpec {
    /// Unique per Run, e.g. for the container name.
    pub name: String,
    /// Pi's arguments, with paths as the environment sees them.
    pub args: Vec<String>,
    /// The complete environment of Pi. Nothing comes from the host (spec §5.4).
    pub env: Vec<(String, String)>,
    pub mounts: Vec<Mount>,
}

/// A host directory made visible inside the environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub host: PathBuf,
    pub inside: String,
    pub read_only: bool,
}

/// A started Pi: its stdio and a handle on the process.
pub struct Launched {
    pub stdin: Box<dyn AsyncWrite + Send + Unpin>,
    pub stdout: Box<dyn AsyncRead + Send + Unpin>,
    pub process: Box<dyn Process>,
}

#[async_trait]
pub trait Process: Send {
    /// Waits for the exit. `None` means killed by a signal.
    async fn wait(&mut self) -> Result<Option<i32>>;

    async fn kill(&mut self) -> Result<()>;
}

#[async_trait]
pub trait Launcher: Send + Sync {
    async fn start(&self, spec: RunSpec) -> Result<Launched>;

    /// Stops what an earlier control plane left running: one killed outright never
    /// stopped its Pis, and they would go on spending on revoked tokens.
    async fn clean_up(&self) -> Result<()> {
        Ok(())
    }
}

/// Who Pi runs as inside the container (D90).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContainerUser {
    pub uid: u32,
    pub gid: u32,
}

impl ContainerUser {
    /// The owner of `path`. Bind mounts keep numeric owners, so running as the owner
    /// of the data dir lets Pi write its mounts and lets us remove what it wrote.
    pub fn owner_of(path: &Path) -> Result<Self> {
        let metadata = std::fs::metadata(path)
            .map_err(|e| Error::Internal(format!("{}: {e}", path.display())))?;
        Ok(Self {
            uid: metadata.uid(),
            gid: metadata.gid(),
        })
    }
}

/// What one Run's container may take of the host (D113): past the memory the kernel
/// kills it, the processor is shared out, and a fork bomb hits the process limit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Resources {
    pub memory_mib: u32,
    pub cpus: f64,
    pub pids: u32,
}

impl Default for Resources {
    fn default() -> Self {
        Self {
            memory_mib: 1024,
            cpus: 0.5,
            pids: 256,
        }
    }
}

/// The label on every container of ours; its value tells control planes apart.
const INSTANCE_LABEL: &str = "sona-plane.instance";

/// Runs Pi in a fresh container per Run, through the `docker` CLI (D83).
pub struct DockerLauncher {
    image: String,
    network: Option<String>,
    user: ContainerUser,
    resources: Resources,
    /// The `INSTANCE_LABEL` value: what `clean_up` removes, and only that.
    instance: String,
}

impl DockerLauncher {
    /// `network` is the Docker network agents join; Docker's default bridge if `None` (D88).
    /// `instance` names this control plane among others on the same Docker, e.g. by
    /// its data dir.
    pub fn new(
        image: impl Into<String>,
        network: Option<String>,
        user: ContainerUser,
        resources: Resources,
        instance: impl Into<String>,
    ) -> Self {
        Self {
            image: image.into(),
            network,
            user,
            resources,
            instance: instance.into(),
        }
    }

    fn label(&self) -> String {
        format!("{INSTANCE_LABEL}={}", self.instance)
    }

    /// The `docker run` arguments. Environment values are not among them: `-e NAME`
    /// takes each value from the CLI's own environment, so no token shows up in `ps`.
    fn args(&self, spec: &RunSpec) -> Vec<String> {
        let mut args: Vec<String> = [
            "run",
            "--interactive",
            "--rm",
            "--name",
            &spec.name,
            "--label",
            &self.label(),
            "--workdir",
            WORKDIR,
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges",
            "--read-only",
            "--tmpfs",
            "/tmp",
        ]
        .map(str::to_owned)
        .to_vec();
        args.extend([
            "--user".to_owned(),
            format!("{}:{}", self.user.uid, self.user.gid),
        ]);
        // Swap equal to memory: no swapping past the limit, the kernel kills instead.
        let memory = format!("{}m", self.resources.memory_mib);
        args.extend([
            "--memory".to_owned(),
            memory.clone(),
            "--memory-swap".to_owned(),
            memory,
            "--cpus".to_owned(),
            self.resources.cpus.to_string(),
            "--pids-limit".to_owned(),
            self.resources.pids.to_string(),
        ]);
        if let Some(network) = &self.network {
            args.extend(["--network".to_owned(), network.clone()]);
        }
        for mount in &spec.mounts {
            let mut volume = format!("{}:{}", mount.host.display(), mount.inside);
            if mount.read_only {
                volume.push_str(":ro");
            }
            args.extend(["--volume".to_owned(), volume]);
        }
        for (name, _) in &spec.env {
            args.extend(["--env".to_owned(), name.clone()]);
        }
        args.push(self.image.clone());
        args.extend(spec.args.iter().cloned());
        args
    }
}

#[async_trait]
impl Launcher for DockerLauncher {
    async fn start(&self, spec: RunSpec) -> Result<Launched> {
        // The CLI keeps the host environment it needs to find Docker; the container
        // gets only the variables named in its arguments.
        let mut child = Command::new("docker")
            .args(self.args(&spec))
            .envs(spec.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Pi writes diagnostics to stderr; they go to the control plane's stderr for now.
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| Error::Internal(format!("cannot start docker: {e}")))?;

        let stdin = child.stdin.take().ok_or_else(|| missing("stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| missing("stdout"))?;
        Ok(Launched {
            stdin: Box::new(stdin),
            stdout: Box::new(stdout),
            process: Box::new(Container {
                name: spec.name,
                cli: child,
            }),
        })
    }

    async fn clean_up(&self) -> Result<()> {
        let listed = Command::new("docker")
            .args(["ps", "--all", "--quiet", "--filter"])
            .arg(format!("label={}", self.label()))
            .stderr(Stdio::null())
            .output()
            .await
            .map_err(Error::internal)?;
        if !listed.status.success() {
            return Err(Error::Internal("docker ps failed".to_owned()));
        }
        let ids: Vec<String> = String::from_utf8_lossy(&listed.stdout)
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        let removed = Command::new("docker")
            .args(["rm", "--force"])
            .args(&ids)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .map_err(Error::internal)?;
        if removed.success() {
            Ok(())
        } else {
            Err(Error::Internal(format!(
                "docker rm of {} left containers failed",
                ids.len()
            )))
        }
    }
}

struct Container {
    name: String,
    cli: Child,
}

#[async_trait]
impl Process for Container {
    async fn wait(&mut self) -> Result<Option<i32>> {
        let status = self.cli.wait().await.map_err(Error::internal)?;
        Ok(status.code())
    }

    /// Killing the CLI would leave the container running, so the container is killed.
    async fn kill(&mut self) -> Result<()> {
        let status = Command::new("docker")
            .args(["kill", &self.name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .map_err(Error::internal)?;
        if status.success() {
            Ok(())
        } else {
            Err(Error::Internal(format!("docker kill {} failed", self.name)))
        }
    }
}

fn missing(stream: &str) -> Error {
    Error::Internal(format!("docker has no {stream}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_stay_out_of_the_command_line() {
        let spec = RunSpec {
            name: "sona-run-1".to_owned(),
            args: vec!["--mode".to_owned(), "rpc".to_owned()],
            env: vec![(
                "SONA_PLANE_RUN_TOKEN".to_owned(),
                "sona_plane_rt_secret".to_owned(),
            )],
            mounts: vec![
                Mount {
                    host: PathBuf::from("/data/agents/coder/work"),
                    inside: "/work".to_owned(),
                    read_only: false,
                },
                Mount {
                    host: PathBuf::from("/opt/extension"),
                    inside: "/agent/extension".to_owned(),
                    read_only: true,
                },
            ],
        };
        let user = ContainerUser {
            uid: 1001,
            gid: 1002,
        };
        let launcher = DockerLauncher::new(
            "sona-plane-agent:dev",
            Some("sona-agents".to_owned()),
            user,
            Resources::default(),
            "/data",
        );
        let args = launcher.args(&spec);
        let line = args.join(" ");

        assert!(!line.contains("secret"));
        assert!(line.contains("--env SONA_PLANE_RUN_TOKEN"));
        assert!(line.contains("--volume /data/agents/coder/work:/work "));
        assert!(line.contains("--volume /opt/extension:/agent/extension:ro"));
        for hardening in [
            "--cap-drop ALL",
            "--security-opt no-new-privileges",
            "--read-only",
            "--network sona-agents",
            "--user 1001:1002",
            "--memory 1024m --memory-swap 1024m",
            "--cpus 0.5",
            "--pids-limit 256",
            "--label sona-plane.instance=/data",
        ] {
            assert!(line.contains(hardening), "missing {hardening}");
        }
        // Pi's arguments come after the image.
        assert!(line.ends_with("sona-plane-agent:dev --mode rpc"));
    }
}
