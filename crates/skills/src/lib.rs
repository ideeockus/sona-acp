//! The skill library (D109): skills from git or proposed by agents, kept as immutable
//! versions under `data_dir/skills`, enabled by the operator after review. New content
//! waits as the skill's update until the operator accepts it (D125). A version's
//! directory stays until the skill is deleted: a Run may still have it mounted.

mod git;
mod snapshot;

use async_trait::async_trait;
use control_plane_common::skills::{
    GitSkill, ProposedFile, Skill, SkillContent, SkillDetail, SkillLibrary, SkillMounts,
    SkillSource, SkillUpdate,
};
use control_plane_common::{Alias, Caller, Error, Result, Timestamp, parse_stored};
use snapshot::Snapshot;
use sqlx::SqlitePool;
use std::path::{Path, PathBuf};

const COLUMNS: &str = "name, description, source, version, enabled, added_by, added_at, updated_at,
     update_description, update_source, update_version, update_found_at";

/// Clears a skill's update, as a `SET` list.
const NO_UPDATE: &str = "update_description = NULL, update_source = NULL, update_version = NULL,
     update_found_at = NULL";

pub struct SqliteSkills {
    pool: SqlitePool,
    /// `data_dir/skills`: a directory per skill, a subdirectory per version.
    root: PathBuf,
}

impl SqliteSkills {
    pub async fn new(pool: SqlitePool, root: PathBuf) -> Result<Self> {
        sqlx::migrate!().run(&pool).await.map_err(Error::internal)?;
        tokio::fs::create_dir_all(&root)
            .await
            .map_err(Error::internal)?;
        Ok(Self { pool, root })
    }

    async fn find(&self, name: &str) -> Result<Option<Skill>> {
        let row: Option<Row> =
            sqlx::query_as(&format!("SELECT {COLUMNS} FROM skills WHERE name = ?"))
                .bind(name)
                .fetch_optional(&self.pool)
                .await
                .map_err(Error::internal)?;
        row.map(Row::into_skill).transpose()
    }

    async fn get(&self, name: &str) -> Result<Skill> {
        self.find(name)
            .await?
            .ok_or_else(|| Error::NotFound(format!("skill {name}")))
    }

    /// Fetches the skill at `source` into a scratch directory and reads it.
    async fn fetch(&self, source: &GitSkill) -> Result<(Snapshot, String)> {
        let scratch = self.root.join(format!(".fetch-{}", uuid::Uuid::now_v7()));
        let fetched = async {
            let git_ref = source.git_ref.as_deref().unwrap_or("HEAD");
            let commit = git::fetch(&source.url, git_ref, &scratch).await?;
            let dir = match source
                .path
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
            {
                Some(path) => {
                    let relative = Path::new(path.trim_matches('/'));
                    if relative
                        .components()
                        .any(|c| !matches!(c, std::path::Component::Normal(_)))
                    {
                        return Err(Error::InvalidInput(format!(
                            "{path:?} is not a path in the repository"
                        )));
                    }
                    scratch.join(relative)
                }
                None => scratch.clone(),
            };
            Ok((Snapshot::read(&dir).await?, commit))
        }
        .await;
        let _ = tokio::fs::remove_dir_all(&scratch).await;
        fetched
    }

    /// Stores a new skill and writes its row, disabled: it is reviewed first.
    async fn insert(&self, snapshot: &Snapshot, source: &SkillSource, by: &Alias) -> Result<Skill> {
        snapshot.store(&self.root).await?;
        let now = Timestamp::now().as_unix_millis();
        let source = serde_json::to_string(source).map_err(Error::internal)?;
        sqlx::query(
            "INSERT INTO skills (name, description, source, version, enabled, added_by, added_at, updated_at)
             VALUES (?, ?, ?, ?, 0, ?, ?, ?)",
        )
        .bind(&snapshot.name)
        .bind(&snapshot.description)
        .bind(&source)
        .bind(&snapshot.version)
        .bind(by.as_str())
        .bind(now)
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(Error::internal)?;
        self.get(&snapshot.name).await
    }

    /// Keeps new content for `current` as its update, beside the version in use (D125).
    /// Content equal to the version in use drops the update: nothing is left to review.
    async fn offer(
        &self,
        current: Skill,
        snapshot: &Snapshot,
        source: &SkillSource,
    ) -> Result<Skill> {
        if snapshot.version == current.version {
            if current.update.is_none() {
                return Ok(current);
            }
            sqlx::query(&format!("UPDATE skills SET {NO_UPDATE} WHERE name = ?"))
                .bind(&current.name)
                .execute(&self.pool)
                .await
                .map_err(Error::internal)?;
            return self.get(&current.name).await;
        }
        if current
            .update
            .as_ref()
            .is_some_and(|u| u.version == snapshot.version)
        {
            return Ok(current);
        }
        snapshot.store(&self.root).await?;
        sqlx::query(
            "UPDATE skills SET update_description = ?, update_source = ?, update_version = ?,
                 update_found_at = ?
             WHERE name = ?",
        )
        .bind(&snapshot.description)
        .bind(serde_json::to_string(source).map_err(Error::internal)?)
        .bind(&snapshot.version)
        .bind(Timestamp::now().as_unix_millis())
        .bind(&current.name)
        .execute(&self.pool)
        .await
        .map_err(Error::internal)?;
        self.get(&current.name).await
    }

    /// What one stored version says and holds.
    async fn content(&self, name: &str, version: &str) -> Result<SkillContent> {
        let snapshot = Snapshot::read(&self.root.join(name).join(version)).await?;
        let instructions = snapshot
            .files
            .iter()
            .find(|(path, _)| path == "SKILL.md")
            .map(|(_, content)| String::from_utf8_lossy(content).into_owned())
            .unwrap_or_default();
        Ok(SkillContent {
            files: snapshot.listing(),
            instructions,
        })
    }
}

#[async_trait]
impl SkillLibrary for SqliteSkills {
    async fn list_skills(&self, caller: &Caller) -> Result<Vec<Skill>> {
        caller.require_operator()?;
        let rows: Vec<Row> = sqlx::query_as(&format!("SELECT {COLUMNS} FROM skills ORDER BY name"))
            .fetch_all(&self.pool)
            .await
            .map_err(Error::internal)?;
        rows.into_iter().map(Row::into_skill).collect()
    }

    async fn get_skill(&self, caller: &Caller, name: &str) -> Result<SkillDetail> {
        caller.require_operator()?;
        let skill = self.get(name).await?;
        let current = self.content(&skill.name, &skill.version).await?;
        let update_content = match &skill.update {
            Some(update) => Some(self.content(&skill.name, &update.version).await?),
            None => None,
        };
        Ok(SkillDetail {
            instructions: current.instructions,
            files: current.files,
            update_content,
            skill,
        })
    }

    async fn add_from_git(&self, caller: &Caller, source: GitSkill) -> Result<Skill> {
        caller.require_operator()?;
        let (snapshot, commit) = self.fetch(&source).await?;
        if self.find(&snapshot.name).await?.is_some() {
            return Err(Error::Conflict(format!(
                "the library already has a skill {}",
                snapshot.name
            )));
        }
        let origin = SkillSource::Git {
            url: source.url,
            git_ref: source.git_ref.unwrap_or_else(|| "HEAD".to_owned()),
            path: source.path.unwrap_or_default(),
            commit,
        };
        self.insert(&snapshot, &origin, caller.alias()).await
    }

    async fn check_skill(&self, caller: &Caller, name: &str) -> Result<Skill> {
        caller.require_operator()?;
        let skill = self.get(name).await?;
        let SkillSource::Git {
            url, git_ref, path, ..
        } = &skill.source
        else {
            return Err(Error::InvalidInput(format!(
                "{name} was proposed by an agent: it changes when the agent proposes it again"
            )));
        };
        let source = GitSkill {
            url: url.clone(),
            git_ref: Some(git_ref.clone()),
            path: Some(path.clone()),
        };
        let (snapshot, commit) = self.fetch(&source).await?;
        if snapshot.name != skill.name {
            return Err(Error::InvalidInput(format!(
                "the skill there is now named {}, not {name}",
                snapshot.name
            )));
        }
        let origin = SkillSource::Git {
            url: url.clone(),
            git_ref: git_ref.clone(),
            path: path.clone(),
            commit,
        };
        self.offer(skill, &snapshot, &origin).await
    }

    async fn accept_update(&self, caller: &Caller, name: &str, version: &str) -> Result<Skill> {
        caller.require_operator()?;
        // The right side reads the row as it was, so the update moves in whole.
        let accepted = sqlx::query(&format!(
            "UPDATE skills SET description = update_description, source = update_source,
                 version = update_version, updated_at = ?, {NO_UPDATE}
             WHERE name = ? AND update_version = ?"
        ))
        .bind(Timestamp::now().as_unix_millis())
        .bind(name)
        .bind(version)
        .execute(&self.pool)
        .await
        .map_err(Error::internal)?;
        if accepted.rows_affected() == 0 {
            // Missing, or the update changed or went after the operator looked.
            let now = self.get(name).await?;
            return Err(Error::Conflict(match now.update {
                Some(update) => format!(
                    "the update of {name} is version {} now, not {version}: review it again",
                    update.version
                ),
                None => format!("skill {name} has no update to accept"),
            }));
        }
        self.get(name).await
    }

    async fn reject_update(&self, caller: &Caller, name: &str) -> Result<Skill> {
        caller.require_operator()?;
        let dropped = sqlx::query(&format!(
            "UPDATE skills SET {NO_UPDATE} WHERE name = ? AND update_version IS NOT NULL"
        ))
        .bind(name)
        .execute(&self.pool)
        .await
        .map_err(Error::internal)?;
        if dropped.rows_affected() == 0 {
            self.get(name).await?;
            return Err(Error::NotFound(format!("an update of skill {name}")));
        }
        self.get(name).await
    }

    async fn enable(&self, caller: &Caller, name: &str, version: &str) -> Result<Skill> {
        caller.require_operator()?;
        let updated = sqlx::query("UPDATE skills SET enabled = 1 WHERE name = ? AND version = ?")
            .bind(name)
            .bind(version)
            .execute(&self.pool)
            .await
            .map_err(Error::internal)?;
        if updated.rows_affected() == 0 {
            // Missing, or its content changed after the operator looked.
            let now = self.get(name).await?;
            return Err(Error::Conflict(format!(
                "skill {name} is at version {} now, not {version}: review it again",
                now.version
            )));
        }
        self.get(name).await
    }

    async fn disable(&self, caller: &Caller, name: &str) -> Result<Skill> {
        caller.require_operator()?;
        let updated = sqlx::query("UPDATE skills SET enabled = 0 WHERE name = ?")
            .bind(name)
            .execute(&self.pool)
            .await
            .map_err(Error::internal)?;
        if updated.rows_affected() == 0 {
            return Err(Error::NotFound(format!("skill {name}")));
        }
        self.get(name).await
    }

    async fn delete_skill(&self, caller: &Caller, name: &str) -> Result<()> {
        caller.require_operator()?;
        let deleted = sqlx::query("DELETE FROM skills WHERE name = ?")
            .bind(name)
            .execute(&self.pool)
            .await
            .map_err(Error::internal)?;
        if deleted.rows_affected() == 0 {
            return Err(Error::NotFound(format!("skill {name}")));
        }
        // A Run started before keeps its mount; the next one has nothing to mount.
        let _ = tokio::fs::remove_dir_all(self.root.join(name)).await;
        Ok(())
    }

    async fn propose(&self, caller: &Caller, files: Vec<ProposedFile>) -> Result<Skill> {
        let Caller::Agent { alias, .. } = caller else {
            return Err(Error::Forbidden("only an agent proposes skills".to_owned()));
        };
        let snapshot = Snapshot::of(
            files
                .into_iter()
                .map(|f| (f.path, f.content.into_bytes()))
                .collect(),
        )?;
        let source = SkillSource::Proposed { by: alias.clone() };
        match self.find(&snapshot.name).await? {
            None => self.insert(&snapshot, &source, alias).await,
            Some(existing) if existing.source == source => {
                self.offer(existing, &snapshot, &source).await
            }
            Some(_) => Err(Error::Conflict(format!(
                "the library already has a skill {}: choose another name",
                snapshot.name
            ))),
        }
    }
}

#[async_trait]
impl SkillMounts for SqliteSkills {
    async fn enabled(&self, names: &[String]) -> Result<Vec<(String, PathBuf)>> {
        let mut mounts = Vec::new();
        for name in names {
            if let Some(skill) = self.find(name).await?
                && skill.enabled
            {
                mounts.push((
                    skill.name.clone(),
                    self.root.join(&skill.name).join(&skill.version),
                ));
            }
        }
        Ok(mounts)
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    name: String,
    description: String,
    source: String,
    version: String,
    enabled: bool,
    added_by: String,
    added_at: i64,
    updated_at: i64,
    update_description: Option<String>,
    update_source: Option<String>,
    update_version: Option<String>,
    update_found_at: Option<i64>,
}

impl Row {
    fn into_skill(self) -> Result<Skill> {
        Ok(Skill {
            name: self.name,
            description: self.description,
            source: serde_json::from_str(&self.source).map_err(Error::internal)?,
            version: self.version,
            enabled: self.enabled,
            added_by: parse_stored(&self.added_by)?,
            added_at: Timestamp::from_unix_millis(self.added_at)?,
            updated_at: Timestamp::from_unix_millis(self.updated_at)?,
            update: match (
                self.update_description,
                self.update_source,
                self.update_version,
                self.update_found_at,
            ) {
                (Some(description), Some(source), Some(version), Some(found_at)) => {
                    Some(SkillUpdate {
                        description,
                        source: serde_json::from_str(&source).map_err(Error::internal)?,
                        version,
                        found_at: Timestamp::from_unix_millis(found_at)?,
                    })
                }
                _ => None,
            },
        })
    }
}

#[cfg(test)]
mod tests;
