//! Cached AI answers and the monthly usage counter (spec §9.1, §11).

use rusqlite::{OptionalExtension, params};

use crate::library::{Library, Result, now};

#[derive(Debug, Clone, PartialEq)]
pub struct CachedAnswer {
    pub response: String,
    pub model: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AiUsage {
    pub requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

impl Library {
    pub fn ai_cached(&self, key: &str) -> Result<Option<CachedAnswer>> {
        Ok(self
            .conn
            .query_row(
                "SELECT response, model FROM ai_cache WHERE key = ?1",
                params![key],
                |r| {
                    Ok(CachedAnswer {
                        response: r.get(0)?,
                        model: r.get(1)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn ai_store(
        &self,
        key: &str,
        book_id: Option<i64>,
        feature: &str,
        response: &str,
        model: &str,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO ai_cache (key, book_id, feature, response, model, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![key, book_id, feature, response, model, now()],
        )?;
        Ok(())
    }

    /// Forget every cached answer.
    pub fn ai_clear_cache(&self) -> Result<()> {
        self.conn.execute("DELETE FROM ai_cache", [])?;
        Ok(())
    }

    /// Count one request in `month` ("2026-12").
    pub fn ai_add_usage(&self, month: &str, input_tokens: u64, output_tokens: u64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO ai_usage (month, requests, input_tokens, output_tokens)
             VALUES (?1, 1, ?2, ?3)
             ON CONFLICT(month) DO UPDATE SET
                requests = requests + 1,
                input_tokens = input_tokens + excluded.input_tokens,
                output_tokens = output_tokens + excluded.output_tokens",
            params![month, input_tokens as i64, output_tokens as i64],
        )?;
        Ok(())
    }

    pub fn ai_usage(&self, month: &str) -> Result<AiUsage> {
        Ok(self
            .conn
            .query_row(
                "SELECT requests, input_tokens, output_tokens FROM ai_usage WHERE month = ?1",
                params![month],
                |r| {
                    Ok(AiUsage {
                        requests: r.get::<_, i64>(0)? as u64,
                        input_tokens: r.get::<_, i64>(1)? as u64,
                        output_tokens: r.get::<_, i64>(2)? as u64,
                    })
                },
            )
            .optional()?
            .unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use crate::{AppPaths, Library};

    #[test]
    fn cache_and_usage() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Library::open(&AppPaths::at(dir.path().join("data")).unwrap()).unwrap();
        assert_eq!(lib.ai_cached("k").unwrap(), None);
        lib.ai_store("k", None, "word", "It means hopeful.", "m")
            .unwrap();
        let hit = lib.ai_cached("k").unwrap().unwrap();
        assert_eq!(hit.response, "It means hopeful.");
        lib.ai_add_usage("2026-12", 100, 20).unwrap();
        lib.ai_add_usage("2026-12", 50, 5).unwrap();
        let u = lib.ai_usage("2026-12").unwrap();
        assert_eq!((u.requests, u.input_tokens, u.output_tokens), (2, 150, 25));
        assert_eq!(lib.ai_usage("2027-01").unwrap().requests, 0);
        lib.ai_clear_cache().unwrap();
        assert_eq!(lib.ai_cached("k").unwrap(), None);
    }
}
