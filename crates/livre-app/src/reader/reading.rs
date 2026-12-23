//! Counts reading time while a book is open: saves the session as it grows,
//! turns the reading speed into "time left", and notices when the daily goal
//! is met or the book is finished.

use std::time::Instant;

use super::*;
use crate::StatsState;
use crate::stats::{self, Place, Tracker};

/// How often a session in progress is saved.
const SAVE_EVERY: Duration = Duration::from_secs(15);
/// Shorter visits aren't reading.
const MIN_SESSION_SECS: i64 = 10;

pub(super) struct Reading {
    book_id: i64,
    title: String,
    tracker: Tracker,
    /// The saved session, once there is one.
    row: Option<i64>,
    day: i64,
    started_at: i64,
    /// Speed from earlier sessions (seconds, fraction of the book).
    known_speed: (f64, f64),
}

impl Reading {
    fn speed(&self) -> (f64, f64) {
        (
            self.known_speed.0 + self.tracker.speed_seconds,
            self.known_speed.1 + self.tracker.speed_fraction,
        )
    }

    /// Past midnight, what follows belongs to a new day and session.
    fn roll_over(&mut self, now: Instant, today: i64) {
        if self.day == today {
            return;
        }
        self.known_speed = self.speed();
        self.tracker = self.tracker.restarted(now);
        self.row = None;
        self.day = today;
        self.started_at = chrono::Utc::now().timestamp();
    }
}

impl Reader {
    /// A book was opened, or reopened in another view (then it goes on).
    pub(super) fn start_reading(&mut self, book: &Book) {
        if self.reading.as_ref().is_some_and(|r| r.book_id == book.id) {
            return;
        }
        self.end_reading();
        if self.stats_db.is_none() {
            self.stats_db = Library::open(&self.paths)
                .map_err(|err| tracing::warn!(%err, "reading stats: no library"))
                .ok();
        }
        let known_speed = self
            .stats_db
            .as_ref()
            .and_then(|lib| lib.reading_speed(book.id).ok())
            .unwrap_or_default();
        self.reading = Some(Reading {
            book_id: book.id,
            title: book.title.clone(),
            tracker: Tracker::new(Instant::now()),
            row: None,
            day: stats::today(),
            started_at: chrono::Utc::now().timestamp(),
            known_speed,
        });
        self.reading_timer
            .start(TimerMode::Repeated, SAVE_EVERY, || {
                with_reader(Reader::reading_tick);
            });
    }

    pub(super) fn end_reading(&mut self) {
        self.reading_timer.stop();
        self.save_reading();
        self.reading = None;
    }

    pub(super) fn reading_activity(&mut self) {
        if let Some(r) = &mut self.reading {
            r.tracker.touch(Instant::now());
        }
    }

    /// A page is on screen. Returns the "time left" line, if it's known.
    pub(super) fn reading_moved(&mut self, place: Place) -> Option<String> {
        let r = self.reading.as_mut()?;
        let finished = r.tracker.moved(Instant::now(), place);
        let hint = stats::time_left(place, r.speed());
        if finished {
            let (id, title) = (r.book_id, r.title.clone());
            if let Err(err) = self.book_finished(id, &title) {
                tracing::warn!(%err, "could not mark the book finished");
            }
        }
        hint
    }

    fn book_finished(&self, id: i64, title: &str) -> livre_core::library::Result<()> {
        let (Some(lib), Some(ui)) = (&self.stats_db, self.weak.upgrade()) else {
            return Ok(());
        };
        if lib.mark_finished(id)? {
            tracing::info!(id, "book finished");
            let count = stats::finished_this_year(lib)?.len();
            ui.global::<StatsState>().invoke_celebrate(
                "Book finished".into(),
                stats::finished_line(title, count, stats::this_year()).into(),
            );
        }
        Ok(())
    }

    fn reading_tick(&mut self) {
        // Listening is reading, though nobody touches anything.
        if let Some(ui) = self.weak.upgrade() {
            let state = ui.global::<ReaderState>();
            if state.get_speaking() && !state.get_speech_paused() {
                self.reading_activity();
            }
        }
        self.save_reading();
    }

    fn save_reading(&mut self) {
        let (Some(r), Some(lib)) = (self.reading.as_mut(), self.stats_db.as_ref()) else {
            return;
        };
        let now = Instant::now();
        let seconds = r.tracker.active_at(now).as_secs() as i64;
        if seconds >= MIN_SESSION_SECS {
            let session = livre_core::Session {
                book_id: r.book_id,
                day: r.day,
                started_at: r.started_at,
                ended_at: chrono::Utc::now().timestamp(),
                seconds_active: seconds,
                pages_turned: r.tracker.pages,
                speed_seconds: r.tracker.speed_seconds,
                speed_fraction: r.tracker.speed_fraction,
            };
            match lib.save_session(r.row, &session) {
                Ok(id) => r.row = Some(id),
                Err(err) => tracing::warn!(%err, "could not save the reading session"),
            }
        }
        let day = r.day;
        r.roll_over(now, stats::today());
        if let Err(err) = self.check_goal(day) {
            tracing::warn!(%err, "could not check the reading goal");
        }
    }

    /// Celebrate, once, on the day the goal is met.
    fn check_goal(&self, day: i64) -> livre_core::library::Result<()> {
        let (Some(lib), Some(ui)) = (&self.stats_db, self.weak.upgrade()) else {
            return Ok(());
        };
        let read = lib.seconds_by_day(day, day)?.first().copied().unwrap_or(0);
        if read < stats::goal_seconds(&self.paths) || !lib.mark_goal_met(day)? {
            return Ok(());
        }
        tracing::info!(read, "daily reading goal met");
        stats::show(&ui, lib, &self.paths)?;
        let state = ui.global::<StatsState>();
        let detail = format!(
            "{} min read   ·   {}",
            state.get_goal_minutes(),
            state.get_streak_text()
        );
        state.invoke_celebrate("Daily goal met".into(), detail.into());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn midnight_starts_a_new_session_and_keeps_the_speed() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let page = |page| Place {
            page,
            total: 100,
            chapter_left: None,
            last: false,
        };
        let mut r = Reading {
            book_id: 1,
            title: String::new(),
            tracker: Tracker::new(start),
            row: Some(7),
            day: 10,
            started_at: 0,
            known_speed: (100.0, 0.1),
        };
        r.tracker.moved(at(0), page(1));
        r.tracker.moved(at(40), page(2));
        let speed = r.speed();
        r.roll_over(at(50), 10); // the same day: nothing happens
        assert_eq!((r.row, r.tracker.pages), (Some(7), 1));

        r.roll_over(at(50), 11);
        assert_eq!((r.row, r.day, r.tracker.pages), (None, 11, 0));
        assert_eq!(r.speed(), speed);
        assert_eq!(r.tracker.active_at(at(60)).as_secs(), 10);
        // Still on page 2: turning it counts for the new day.
        r.tracker.moved(at(70), page(3));
        assert_eq!(r.tracker.pages, 1);
    }
}
