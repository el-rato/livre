//! Reading sessions, the daily goal and finished books (spec §10).
//!
//! Days are plain day numbers in the reader's own time zone, chosen by the
//! caller, so a session keeps its day when the clock or time zone changes.

use rusqlite::params;

use crate::library::{Book, Library, Result, now};

/// Finishing a book again counts again only after this long.
const REREAD_AFTER_SECS: i64 = 30 * 24 * 3600;

#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub book_id: i64,
    pub day: i64,
    /// Unix seconds.
    pub started_at: i64,
    pub ended_at: i64,
    pub seconds_active: i64,
    pub pages_turned: i64,
    /// Time spent on pages that were read through, and how much of the book
    /// they were (0..=1). Together they give the reading speed.
    pub speed_seconds: f64,
    pub speed_fraction: f64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Streak {
    /// Days in a row the goal was met, up to today (or yesterday, while
    /// today's goal is still open).
    pub current: u32,
    pub longest: u32,
    pub met_today: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    pub seconds: i64,
    pub sessions: i64,
    pub pages: i64,
}

impl Library {
    /// Store a session, or update it (`id` from an earlier call).
    pub fn save_session(&self, id: Option<i64>, s: &Session) -> Result<i64> {
        if let Some(id) = id {
            self.conn.execute(
                "UPDATE sessions SET ended_at = ?2, seconds_active = ?3, pages_turned = ?4,
                        speed_seconds = ?5, speed_fraction = ?6
                 WHERE id = ?1",
                params![
                    id,
                    s.ended_at,
                    s.seconds_active,
                    s.pages_turned,
                    s.speed_seconds,
                    s.speed_fraction
                ],
            )?;
            return Ok(id);
        }
        self.conn.execute(
            "INSERT INTO sessions (book_id, day, started_at, ended_at, seconds_active,
                                   pages_turned, speed_seconds, speed_fraction)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                s.book_id,
                s.day,
                s.started_at,
                s.ended_at,
                s.seconds_active,
                s.pages_turned,
                s.speed_seconds,
                s.speed_fraction
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Everything known about how fast a book is read: seconds spent, and
    /// the fraction of the book read in them.
    pub fn reading_speed(&self, book_id: i64) -> Result<(f64, f64)> {
        Ok(self.conn.query_row(
            "SELECT TOTAL(speed_seconds), TOTAL(speed_fraction) FROM sessions WHERE book_id = ?1",
            [book_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    /// Seconds read on each day of `from..=to`, days without reading included.
    pub fn seconds_by_day(&self, from: i64, to: i64) -> Result<Vec<i64>> {
        let mut days = vec![0; (to - from + 1).max(0) as usize];
        let mut stmt = self.conn.prepare(
            "SELECT day, SUM(seconds_active) FROM sessions
             WHERE day BETWEEN ?1 AND ?2 GROUP BY day",
        )?;
        for row in stmt.query_map([from, to], |r| Ok((r.get::<_, i64>(0)?, r.get(1)?)))? {
            let (day, seconds) = row?;
            days[(day - from) as usize] = seconds;
        }
        Ok(days)
    }

    pub fn reading_totals(&self) -> Result<Totals> {
        Ok(self.conn.query_row(
            "SELECT COALESCE(SUM(seconds_active), 0), COUNT(*), COALESCE(SUM(pages_turned), 0)
             FROM sessions",
            [],
            |r| {
                Ok(Totals {
                    seconds: r.get(0)?,
                    sessions: r.get(1)?,
                    pages: r.get(2)?,
                })
            },
        )?)
    }

    /// Record that the goal was met on `day`; true the first time. Kept as a
    /// fact, so changing the goal later doesn't rewrite old streaks.
    pub fn mark_goal_met(&self, day: i64) -> Result<bool> {
        let n = self
            .conn
            .execute("INSERT OR IGNORE INTO goal_days (day) VALUES (?1)", [day])?;
        Ok(n > 0)
    }

    pub fn streak(&self, today: i64) -> Result<Streak> {
        let mut stmt = self
            .conn
            .prepare("SELECT day FROM goal_days WHERE day <= ?1 ORDER BY day")?;
        let days: Vec<i64> = stmt
            .query_map([today], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let (mut run, mut longest) = (0u32, 0u32);
        let mut last = None;
        for &day in &days {
            run = if last == Some(day - 1) { run + 1 } else { 1 };
            longest = longest.max(run);
            last = Some(day);
        }
        Ok(Streak {
            current: if last >= Some(today - 1) { run } else { 0 },
            longest,
            met_today: last == Some(today),
        })
    }

    /// Record that a book was read to its end; false if that was already
    /// known.
    pub fn mark_finished(&self, id: i64) -> Result<bool> {
        let n = self.conn.execute(
            "UPDATE books SET finished_at = ?2
             WHERE id = ?1 AND (finished_at IS NULL OR finished_at < ?2 - ?3)",
            params![id, now(), REREAD_AFTER_SECS],
        )?;
        Ok(n > 0)
    }

    /// Books finished in `from..to` (Unix seconds), latest first.
    pub fn finished_between(&self, from: i64, to: i64) -> Result<Vec<Book>> {
        self.select_where(
            &format!("finished_at >= {from} AND finished_at < {to} ORDER BY finished_at DESC"),
            1000,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AppPaths;

    fn library() -> (tempfile::TempDir, Library) {
        let dir = tempfile::tempdir().unwrap();
        let lib = Library::open(&AppPaths::at(dir.path().join("data")).unwrap()).unwrap();
        for (id, hash) in [(1, "a"), (2, "b")] {
            lib.conn
                .execute(
                    "INSERT INTO books (id, hash, format, title, file_path, source, added_at,
                                        last_opened_at, progress)
                     VALUES (?1, ?2, 'epub', ?2, '/x', 'import', 0, 5, 1.0)",
                    params![id, hash],
                )
                .unwrap();
        }
        (dir, lib)
    }

    fn session(day: i64, seconds: i64) -> Session {
        Session {
            book_id: 1,
            day,
            started_at: 0,
            ended_at: seconds,
            seconds_active: seconds,
            pages_turned: 4,
            speed_seconds: 100.0,
            speed_fraction: 0.05,
        }
    }

    #[test]
    fn sessions_add_up_and_update_in_place() {
        let (_dir, lib) = library();
        let id = lib.save_session(None, &session(10, 60)).unwrap();
        assert_eq!(lib.save_session(Some(id), &session(10, 90)).unwrap(), id);
        lib.save_session(None, &session(12, 30)).unwrap();
        assert_eq!(lib.seconds_by_day(9, 12).unwrap(), [0, 90, 0, 30]);
        let t = lib.reading_totals().unwrap();
        assert_eq!((t.seconds, t.sessions, t.pages), (120, 2, 8));
        let (secs, frac) = lib.reading_speed(1).unwrap();
        assert!((secs / frac - 2000.0).abs() < 1e-6);
        assert_eq!(lib.reading_speed(2).unwrap(), (0.0, 0.0));
    }

    #[test]
    fn reading_time_outlives_its_book() {
        let (_dir, lib) = library();
        lib.save_session(None, &session(10, 60)).unwrap();
        lib.conn
            .execute("DELETE FROM books WHERE id = 1", [])
            .unwrap();
        assert_eq!(lib.reading_totals().unwrap().seconds, 60);
    }

    #[test]
    fn streaks() {
        let (_dir, lib) = library();
        assert_eq!(lib.streak(10).unwrap(), Streak::default());
        for day in [1, 2, 3, 4, 8, 9] {
            assert!(lib.mark_goal_met(day).unwrap());
        }
        assert!(!lib.mark_goal_met(9).unwrap());
        let s = |today| {
            let s = lib.streak(today).unwrap();
            (s.current, s.longest, s.met_today)
        };
        assert_eq!(s(9), (2, 4, true));
        assert_eq!(s(10), (2, 4, false)); // today is still open
        assert_eq!(s(11), (0, 4, false)); // a day was missed
    }

    #[test]
    fn finished_books_leave_continue_reading() {
        let (_dir, lib) = library();
        assert_eq!(lib.continue_reading(9).unwrap().len(), 2);
        assert!(lib.mark_finished(1).unwrap());
        assert!(!lib.mark_finished(1).unwrap());
        assert_eq!(lib.continue_reading(9).unwrap()[0].id, 2);
        let t = now();
        assert_eq!(lib.finished_between(t - 60, t + 60).unwrap()[0].id, 1);
        assert!(lib.finished_between(0, t - 60).unwrap().is_empty());
        // Read again from the start: it's back, and still counts as finished.
        lib.conn
            .execute("UPDATE books SET progress = 0.1 WHERE id = 1", [])
            .unwrap();
        assert_eq!(lib.continue_reading(9).unwrap().len(), 2);
    }
}
