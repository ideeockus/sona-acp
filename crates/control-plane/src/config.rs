//! The configuration file, TOML, given by `--config`.
//!
//! No secrets live here: `[providers]` names variables, and their values come from
//! the control plane's own environment (D127).

use control_plane_common::Alias;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The operator (D3). `init` creates its credential.
    pub operator: Alias,
    /// Databases, the journal, agent workdirs and per-Run files (D81). Absolute.
    pub data_dir: PathBuf,
    /// Where the API listens: loopback, or the gateway of the agent network (D88).
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    /// Where agents reach the API from their containers (D88).
    pub api_url: String,
    /// The Docker network agents join (D88).
    pub agent_network: Option<String>,
    /// The image agents run in (D61).
    pub agent_image: String,
    /// The directory of our Pi extension. Absolute.
    pub extension: PathBuf,
    /// Model providers for Pi (D62). Absolute.
    pub models_json: Option<PathBuf>,
    /// `[providers]`: each model provider Pi may use, with the variable of the
    /// control plane's environment that holds its key (D127). Pi gets no key: its
    /// requests to the model go through the key proxy.
    #[serde(default)]
    pub providers: BTreeMap<String, String>,
    /// Days of closed journal files to keep (D74).
    #[serde(default = "default_retention_days")]
    pub journal_retention_days: u32,
    #[serde(default)]
    pub limits: Limits,
    /// File Storage on an S3 store, RustFS (D106). Without it, files are off.
    pub storage: Option<Storage>,
    #[serde(default)]
    pub container: Container,
    #[serde(default)]
    pub web: Web,
}

/// `[web]`: pages and search for agents (D114). Pages work without it; search and
/// JavaScript rendering are on when configured.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Web {
    pub search: Option<SearchKind>,
    /// SearXNG from deploy/compose.yaml, when `search = "searxng"`.
    #[serde(default = "default_searxng")]
    pub searxng: String,
    /// Lightpanda's image, pinned by digest; JavaScript rendering is off without it.
    pub render_image: Option<String>,
    /// The port of the proxy the browser goes through, on the API's address. A free
    /// one when not given; set it where a firewall lets containers reach only named
    /// ports.
    pub render_proxy_port: Option<u16>,
}

/// Brave's key comes from `SONA_BRAVE_API_KEY`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchKind {
    Searxng,
    Brave,
}

fn default_searxng() -> String {
    "http://127.0.0.1:8888".to_owned()
}

/// `[container]`: what one Run's container may take of the host (D113), each key
/// optional.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Container {
    pub memory_mib: u32,
    pub cpus: f64,
    pub pids: u32,
}

impl Default for Container {
    fn default() -> Self {
        let resources = control_plane_agent_runtime::launcher::Resources::default();
        Self {
            memory_mib: resources.memory_mib,
            cpus: resources.cpus,
            pids: resources.pids,
        }
    }
}

impl Container {
    pub fn to_resources(&self) -> control_plane_agent_runtime::launcher::Resources {
        control_plane_agent_runtime::launcher::Resources {
            memory_mib: self.memory_mib,
            cpus: self.cpus,
            pids: self.pids,
        }
    }

    /// Pi on Node needs some room; a zero would make every Run fail at start.
    fn check(&self) -> Result<(), String> {
        if self.memory_mib < 256 {
            return Err("container.memory_mib must be at least 256".to_owned());
        }
        if !(self.cpus.is_finite() && self.cpus > 0.0) {
            return Err("container.cpus must be a positive number".to_owned());
        }
        if self.pids < 32 {
            return Err("container.pids must be at least 32".to_owned());
        }
        Ok(())
    }
}

/// `[storage]`. The keys come from `SONA_S3_ACCESS_KEY` and `SONA_S3_SECRET_KEY`,
/// the same variables `deploy/compose.yaml` gives RustFS.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Storage {
    /// Where the store listens, e.g. `http://127.0.0.1:9000`.
    pub endpoint: String,
    #[serde(default = "default_bucket")]
    pub bucket: String,
}

fn default_bucket() -> String {
    "sona".to_owned()
}

/// Safeguards against a runaway chain (D100): `[limits]`, each key optional.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Limits {
    /// Runs one chain may take since it began or was last resumed.
    pub runs_per_chain: u32,
    /// Dollars one chain may spend since it began or was last resumed.
    pub cost_per_chain_usd: f64,
    /// Runs one agent may start within `wake_window_minutes`.
    pub wakes_per_agent: u32,
    pub wake_window_minutes: u32,
    /// Minutes one Run may work before it is aborted.
    pub run_minutes: u32,
}

impl Default for Limits {
    fn default() -> Self {
        let limits = control_plane_agent_runtime::Limits::default();
        Self {
            runs_per_chain: limits.runs_per_chain,
            cost_per_chain_usd: limits.cost_per_chain_micros as f64 / 1e6,
            wakes_per_agent: limits.wakes_per_window,
            wake_window_minutes: (limits.wake_window.as_secs() / 60) as u32,
            run_minutes: (limits.run_time.as_secs() / 60) as u32,
        }
    }
}

impl Limits {
    pub fn to_runtime(&self) -> control_plane_agent_runtime::Limits {
        control_plane_agent_runtime::Limits {
            runs_per_chain: self.runs_per_chain,
            cost_per_chain_micros: (self.cost_per_chain_usd * 1e6).round() as u64,
            wakes_per_window: self.wakes_per_agent,
            wake_window: Duration::from_secs(u64::from(self.wake_window_minutes) * 60),
            run_time: Duration::from_secs(u64::from(self.run_minutes) * 60),
        }
    }

    /// A zero limit would stop every chain at once.
    fn check(&self) -> Result<(), String> {
        if [
            self.runs_per_chain,
            self.wakes_per_agent,
            self.wake_window_minutes,
            self.run_minutes,
        ]
        .contains(&0)
        {
            return Err("limits must be above zero".to_owned());
        }
        if !(self.cost_per_chain_usd.is_finite() && self.cost_per_chain_usd > 0.0) {
            return Err("limits.cost_per_chain_usd must be a positive number".to_owned());
        }
        Ok(())
    }
}

fn default_listen() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 7700))
}

fn default_retention_days() -> u32 {
    7
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn parse(text: &str) -> Result<Self, String> {
        let config: Self = toml::from_str(text).map_err(|e| e.to_string())?;
        // Agents run with another working directory, so a relative path would mislead.
        let paths = [
            Some(&config.data_dir),
            Some(&config.extension),
            config.models_json.as_ref(),
        ];
        for path in paths.into_iter().flatten() {
            if !path.is_absolute() {
                return Err(format!("{} must be an absolute path", path.display()));
            }
        }
        if !is_internal(config.listen.ip()) {
            return Err(format!(
                "listen {} must be a loopback or private address: the API never faces the internet",
                config.listen
            ));
        }
        check_providers(&config.providers)?;
        config.limits.check()?;
        config.container.check()?;
        Ok(config)
    }
}

/// Provider names as Pi spells them, and variable names as a shell does.
fn check_providers(providers: &BTreeMap<String, String>) -> Result<(), String> {
    for (provider, variable) in providers {
        let name_ok = !provider.is_empty()
            && provider
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b));
        if !name_ok {
            return Err(format!(
                "providers: {provider:?} is not a provider name: lowercase letters, digits, '-', '_' or '.'"
            ));
        }
        let variable_ok = !variable.is_empty()
            && !variable.as_bytes()[0].is_ascii_digit()
            && variable
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if !variable_ok {
            return Err(format!(
                "providers.{provider}: {variable:?} is not an environment variable name"
            ));
        }
    }
    Ok(())
}

/// Loopback, or a private IPv4 address such as a Docker network gateway.
/// `0.0.0.0` is neither: it would listen on public interfaces too.
fn is_internal(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private(),
        IpAddr::V6(ip) => ip.is_loopback(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = r#"
        operator = "user"
        data_dir = "/var/lib/control-plane"
        agent_image = "sona-plane-agent:dev"
        extension = "/opt/control-plane/extension"
        api_url = "http://host.docker.internal:7700"
    "#;

    #[test]
    fn fills_defaults() {
        let config = Config::parse(MINIMAL).unwrap();
        assert_eq!(config.listen, "127.0.0.1:7700".parse().unwrap());
        assert!(config.agent_network.is_none());
        assert_eq!(config.journal_retention_days, 7);
        assert!(config.providers.is_empty());
        assert!(config.models_json.is_none());
        let limits = config.limits.to_runtime();
        assert_eq!(limits.runs_per_chain, 30);
        assert_eq!(limits.cost_per_chain_micros, 5_000_000);
        assert_eq!(limits.wakes_per_window, 20);
        assert_eq!(limits.wake_window, Duration::from_secs(600));
        assert_eq!(limits.run_time, Duration::from_secs(7200));
    }

    #[test]
    fn takes_limits_in_part() {
        let config =
            Config::parse(&format!("{MINIMAL}\n[limits]\ncost_per_chain_usd = 0.5")).unwrap();
        let limits = config.limits.to_runtime();
        assert_eq!(limits.cost_per_chain_micros, 500_000);
        assert_eq!(limits.runs_per_chain, 30);
        for invalid in [
            "runs_per_chain = 0",
            "cost_per_chain_usd = -1.0",
            "wake_window_minutes = 0",
        ] {
            assert!(
                Config::parse(&format!("{MINIMAL}\n[limits]\n{invalid}")).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn container_limits_have_defaults_and_a_floor() {
        let config = Config::parse(MINIMAL).unwrap();
        let resources = config.container.to_resources();
        assert_eq!(
            (resources.memory_mib, resources.cpus, resources.pids),
            (1024, 0.5, 256)
        );
        let config = Config::parse(&format!("{MINIMAL}\n[container]\ncpus = 2")).unwrap();
        assert_eq!(config.container.to_resources().cpus, 2.0);
        for invalid in ["memory_mib = 64", "cpus = 0", "pids = 4"] {
            assert!(
                Config::parse(&format!("{MINIMAL}\n[container]\n{invalid}")).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn example_stays_valid() {
        Config::parse(include_str!("../../../control-plane.example.toml")).unwrap();
    }

    #[test]
    fn rejects_relative_paths() {
        let relative = MINIMAL.replace("/opt/control-plane/extension", "extension");
        assert!(Config::parse(&relative).unwrap_err().contains("absolute"));
        let models = format!("{MINIMAL}\nmodels_json = \"models.json\"");
        assert!(Config::parse(&models).unwrap_err().contains("absolute"));
    }

    #[test]
    fn rejects_unknown_keys() {
        // A typo must not silently fall back to a default.
        let typo = format!("{MINIMAL}\nlisten_on = \"127.0.0.1:8080\"");
        assert!(Config::parse(&typo).is_err());
    }

    #[test]
    fn listens_only_on_internal_addresses() {
        let listen = |address: &str| Config::parse(&format!("{MINIMAL}\nlisten = \"{address}\""));
        assert!(listen("127.0.0.1:7700").is_ok());
        assert!(listen("172.30.0.1:7700").is_ok());
        assert!(listen("[::1]:7700").is_ok());
        for public in ["0.0.0.0:7700", "[::]:7700", "203.0.113.5:7700"] {
            assert!(listen(public).unwrap_err().contains("private"), "{public}");
        }
    }

    #[test]
    fn providers_name_a_variable_each() {
        let config = Config::parse(&format!(
            "{MINIMAL}\n[providers]\nopencode-go = \"OPENCODE_API_KEY\""
        ))
        .unwrap();
        assert_eq!(config.providers["opencode-go"], "OPENCODE_API_KEY");
        for invalid in [
            "OpenAI = \"OPENAI_API_KEY\"",
            "openai = \"\"",
            "openai = \"1KEY\"",
            "openai = \"OPENAI-KEY\"",
        ] {
            assert!(
                Config::parse(&format!("{MINIMAL}\n[providers]\n{invalid}")).is_err(),
                "{invalid}"
            );
        }
        // The old list fails loudly instead of leaving Pi without a key.
        assert!(Config::parse(&format!("{MINIMAL}\nprovider_env = [\"KEY\"]")).is_err());
    }

    #[test]
    fn rejects_invalid_operator() {
        let invalid = MINIMAL.replace("\"user\"", "\"@User\"");
        assert!(Config::parse(&invalid).is_err());
    }
}
