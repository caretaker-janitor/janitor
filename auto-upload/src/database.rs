//! Database access for backfill.
//!
//! One `SELECT DISTINCT ON` over `debian_build`, optionally filtered by
//! distribution.

use janitor_types::RunId;
use sqlx::PgPool;
use tracing::{debug, info};

use crate::error::Result;

/// Handle onto the shared janitor database pool.
pub struct DatabaseClient {
    shared_db: janitor::database::Database,
}

/// One row of the backfill query result.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DebianBuild {
    /// Debian suite the build targeted.
    pub distribution: String,
    /// Source package name.
    pub source: String,
    /// Run ID; used to look up the artifacts.
    pub run_id: RunId,
}

impl DatabaseClient {
    /// Connect with a small pool (backfill is single-threaded).
    pub async fn new(database_url: &str) -> Result<Self> {
        info!(
            "connecting to database: {}",
            database_url.split('@').next_back().unwrap_or("***")
        );

        let config = janitor::database::DatabaseConfig::new(database_url).with_max_connections(5);
        let shared_db = janitor::database::Database::connect_with_config(config).await?;

        Ok(Self { shared_db })
    }

    fn pool(&self) -> &PgPool {
        self.shared_db.pool()
    }

    /// Latest run for each `(distribution, source)`, filtered if the caller supplied a list.
    pub async fn get_backfill_builds(
        &self,
        distributions: Option<&[String]>,
    ) -> Result<Vec<DebianBuild>> {
        info!("querying backfill builds");
        if let Some(distributions) = distributions {
            debug!("filtering by distributions: {:?}", distributions);
        }

        let builds: Vec<DebianBuild> = sqlx::query_as(
            "SELECT DISTINCT ON (distribution, source) distribution, source, run_id
             FROM debian_build
             JOIN run ON run.id = debian_build.run_id
             WHERE $1::text[] IS NULL OR distribution = ANY($1::text[])
             ORDER BY distribution, source, version DESC, run.finish_time DESC NULLS LAST, run.id",
        )
        .bind(distributions)
        .fetch_all(self.pool())
        .await?;

        info!("found {} builds for backfill", builds.len());
        Ok(builds)
    }
}

#[cfg(test)]
mod tests {
    use super::DatabaseClient;
    use janitor::test_with_database;

    async fn insert_build(pool: &sqlx::PgPool, run_id: &str, finish_time: &str) {
        sqlx::query(
            "INSERT INTO run (id, command, campaign, codebase, result_code, start_time, finish_time,
                              logfilenames, change_set)
             VALUES ($1, '', 'control', 'hello', 'success',
                     $2::timestamp - INTERVAL '1 minute', $2::timestamp, '{}', 'cs-1')",
        )
        .bind(run_id)
        .bind(finish_time)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO debian_build (run_id, version, distribution, source)
             VALUES ($1, '2.10-3', 'unchanged', 'hello')",
        )
        .bind(run_id)
        .execute(pool)
        .await
        .unwrap();
    }

    test_with_database! {
        schema = Debian;
        async fn backfill_takes_the_newest_run_of_the_same_version(test_db: TestDatabase) {
            let pool = test_db.pool();
            sqlx::query(
                "INSERT INTO codebase (name, branch_url, url, vcs_type)
                 VALUES ('hello', 'https://example.invalid/hello', 'https://example.invalid/hello', 'git')",
            )
            .execute(pool)
            .await
            .unwrap();
            sqlx::query("INSERT INTO change_set (id, campaign) VALUES ('cs-1', 'control')")
                .execute(pool)
                .await
                .unwrap();
            insert_build(pool, "run-old", "2026-01-01 10:00").await;
            insert_build(pool, "run-new", "2026-01-02 10:00").await;

            let db = DatabaseClient {
                shared_db: janitor::database::Database::from_pool(pool.clone()),
            };
            let builds = db.get_backfill_builds(None).await.unwrap();
            let picked: Vec<&str> = builds.iter().map(|b| b.run_id.as_str()).collect();
            assert_eq!(picked, vec!["run-new"]);
        }
    }
}
