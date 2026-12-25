//! Reading stats and the daily goal (spec §10): what counts as reading, how
//! fast it goes, and the numbers behind the Stats page.

use std::cell::Cell;
use std::time::{Duration, Instant};

use chrono::{Datelike, Local, NaiveDate, TimeZone};
use livre_core::{AppPaths, Library, Settings};
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel};

use crate::{AppWindow, StatBar, StatsState};

/// Without a page turn, key or mouse move for this long, reading has paused.
const IDLE: Duration = Duration::from_secs(120);
/// Pages passed faster than this are being flipped, not read.
const MIN_DWELL: Duration = Duration::from_secs(3);
/// Reading time needed before a book's speed says anything.
const MIN_SPEED_SECS: f64 = 60.0;
/// Goals offered, in minutes.
const GOALS: [u32; 10] = [5, 10, 15, 20, 30, 45, 60, 90, 120, 180];

/// Where a page is in its book. Only known once every page has been counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub page: usize,
    pub total: usize,
    /// Pages after this one in the chapter; `None` without chapters.
    pub chapter_left: Option<usize>,
    /// The book's last page is on screen.
    pub last: bool,
}

/// Measures one stretch of reading. Time is passed in, so it can be tested.
pub struct Tracker {
    active: Duration,
    last_activity: Instant,
    place: Option<Place>,
    /// `active` when the current page came up.
    page_since: Duration,
    pub pages: i64,
    pub speed_seconds: f64,
    pub speed_fraction: f64,
}

impl Tracker {
    pub fn new(now: Instant) -> Self {
        Self {
            active: Duration::ZERO,
            last_activity: now,
            place: None,
            page_since: Duration::ZERO,
            pages: 0,
            speed_seconds: 0.0,
            speed_fraction: 0.0,
        }
    }

    /// The same page, counting from zero (a new day).
    pub fn restarted(&self, now: Instant) -> Self {
        Self {
            place: self.place,
            ..Self::new(now)
        }
    }

    /// The reader did something.
    pub fn touch(&mut self, now: Instant) {
        self.active = self.active_at(now);
        self.last_activity = now;
    }

    /// Reading time so far, without the pauses.
    pub fn active_at(&self, now: Instant) -> Duration {
        self.active + now.saturating_duration_since(self.last_activity).min(IDLE)
    }

    /// A page is on screen (maybe the same one, redrawn). True when reading
    /// on has just reached the end of the book.
    pub fn moved(&mut self, now: Instant, place: Place) -> bool {
        let Some(old) = self.place.replace(place) else {
            self.touch(now);
            self.page_since = self.active;
            return false;
        };
        if (old.page, old.total) == (place.page, place.total) {
            return false;
        }
        self.touch(now);
        let dwell = self.active - self.page_since;
        self.page_since = self.active;
        // One page on, or two in a spread; anything else is a jump, and a
        // different total is the same text in a new layout.
        let step = place.page.saturating_sub(old.page);
        if old.total != place.total || !(1..=2).contains(&step) || dwell < MIN_DWELL {
            return false;
        }
        self.pages += step as i64;
        self.speed_seconds += dwell.as_secs_f64();
        self.speed_fraction += step as f64 / place.total as f64;
        place.last
    }
}

/// "12 min left in chapter · 4 h 20 min left in book", once the speed (seconds
/// for a fraction of the book) is known well enough.
pub fn time_left(place: Place, (seconds, fraction): (f64, f64)) -> Option<String> {
    if seconds < MIN_SPEED_SECS || fraction <= 0.0 || place.total == 0 {
        return None;
    }
    let per_page = seconds / fraction / place.total as f64;
    let left = |pages: usize| duration(pages as f64 * per_page);
    let book = place.total.saturating_sub(place.page + 1);
    if place.last || book == 0 {
        return None;
    }
    let in_book = format!("{} left in book", left(book));
    Some(match place.chapter_left {
        // The last chapter: both would say the same.
        Some(n) if n >= book => in_book,
        Some(0) => format!("Last page in chapter   ·   {in_book}"),
        Some(n) => format!("{} left in chapter   ·   {in_book}", left(n)),
        None => in_book,
    })
}

/// "3 h left" for a book read up to `progress`, once the pace is known.
pub fn book_left(progress: f64, (seconds, fraction): (f64, f64)) -> Option<String> {
    if seconds < MIN_SPEED_SECS || fraction <= 0.0 || progress >= 0.97 {
        return None;
    }
    let left = (1.0 - progress) * seconds / fraction;
    // Past an hour, minutes would claim more than is known.
    Some(if left >= 3600.0 {
        format!("about {} h left", (left / 3600.0).round())
    } else {
        format!("{} left", duration(left))
    })
}

/// "less than a minute", "12 min", "4 h 20 min".
fn duration(seconds: f64) -> String {
    let minutes = (seconds / 60.0).round() as i64;
    match (minutes / 60, minutes % 60) {
        (0, 0) => "less than a minute".into(),
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

/// Today as a day number, in local time.
pub fn today() -> i64 {
    i64::from(Local::now().date_naive().num_days_from_ce())
}

fn date(day: i64) -> NaiveDate {
    NaiveDate::from_num_days_from_ce_opt(day as i32).unwrap_or_default()
}

/// Unix seconds when `year` starts here.
fn year_start(year: i32) -> i64 {
    Local
        .with_ymd_and_hms(year, 1, 1, 0, 0, 0)
        .earliest()
        .map_or(0, |t| t.timestamp())
}

pub fn goal_seconds(paths: &AppPaths) -> i64 {
    i64::from(
        Settings::load(&paths.settings_file())
            .stats
            .goal_minutes
            .max(1),
    ) * 60
}

/// Bars scaled to the largest value; `goal` keeps its line inside the chart.
fn bars(values: Vec<(String, i64)>, goal: i64) -> (ModelRc<StatBar>, f32) {
    let max = values.iter().map(|v| v.1).max().unwrap_or(0).max(goal);
    let scale = |v: i64| v as f32 / max.max(1) as f32;
    let n = values.len();
    let bars: Vec<StatBar> = values
        .into_iter()
        .enumerate()
        .map(|(i, (label, seconds))| StatBar {
            initial: label.chars().take(1).collect::<String>().into(),
            label: label.into(),
            fraction: scale(seconds),
            value: short_time(seconds).into(),
            current: i + 1 == n,
        })
        .collect();
    (ModelRc::new(VecModel::from(bars)), scale(goal))
}

/// Compact time for above a bar: "8m", "1.1h"; empty for nothing.
fn short_time(seconds: i64) -> String {
    match seconds / 60 {
        0 if seconds > 0 => "<1m".into(),
        0 => String::new(),
        m if m < 60 => format!("{m}m"),
        m => format!("{:.1}h", m as f64 / 60.0),
    }
}

/// "1 h 20 min in all"; empty for nothing.
fn note(seconds: i64, what: &str) -> String {
    if seconds < 60 {
        return String::new();
    }
    format!("{} {what}", duration(seconds as f64))
}

/// The line under "Book finished".
pub fn finished_line(title: &str, count: usize, year: i32) -> String {
    let mut short: String = title.chars().take(40).collect();
    if short.len() < title.len() {
        short = format!("{}…", short.trim_end());
    }
    let books = if count == 1 { "book" } else { "books" };
    format!("{short}   ·   {count} {books} read in {year}")
}

pub fn this_year() -> i32 {
    date(today()).year()
}

/// Books finished this year, latest first.
pub fn finished_this_year(lib: &Library) -> livre_core::library::Result<Vec<livre_core::Book>> {
    let year = this_year();
    lib.finished_between(year_start(year), year_start(year + 1))
}

/// Fill Home's goal ring and the Stats page.
pub fn show(ui: &AppWindow, lib: &Library, paths: &AppPaths) -> livre_core::library::Result<()> {
    let state = ui.global::<StatsState>();
    let today = today();
    let goal = goal_seconds(paths);

    // The last 7 days, and the 8 weeks (from Monday) up to this one.
    let monday = today - i64::from(date(today).weekday().num_days_from_monday());
    let first = monday - 7 * 7;
    let days = lib.seconds_by_day(first, today)?;
    let on = |day: i64| days.get((day - first) as usize).copied().unwrap_or(0);
    let read_today = on(today);
    if read_today >= goal {
        lib.mark_goal_met(today)?; // e.g. the goal was just lowered
    }
    let streak = lib.streak(today)?;

    let last_7: i64 = (today - 6..=today).map(on).sum();
    state.set_days_note(note(last_7, "in all").into());
    // Averaged over the weeks since reading began, not over empty ones.
    let since = (first..=today).find(|&d| on(d) > 0);
    let weekly = since.map_or(0, |d| {
        (d..=today).map(on).sum::<i64>() / ((monday - d + 6).div_euclid(7) + 1).max(1)
    });
    state.set_weeks_note(note(weekly, "a week on average").into());

    let (week, goal_line) = bars(
        (today - 6..=today)
            .map(|d| (date(d).format("%a").to_string(), on(d)))
            .collect(),
        goal,
    );
    let (weeks, _) = bars(
        (0..8)
            .map(|w| first + w * 7)
            .map(|d| {
                (
                    date(d).format("%b %-d").to_string(),
                    (d..d + 7).map(on).sum(),
                )
            })
            .collect(),
        0,
    );
    let totals = lib.reading_totals()?;

    state.set_goal_minutes((goal / 60) as i32);
    state.set_today_minutes((read_today / 60) as i32);
    state.set_goal_fraction((read_today as f32 / goal as f32).min(1.0));
    // Against the goal as it is now; the streak keeps what was met before.
    state.set_goal_met(read_today >= goal);
    state.set_streak(streak.current as i32);
    state.set_longest(streak.longest as i32);
    state.set_days(week);
    state.set_goal_line(goal_line);
    state.set_weeks(weeks);
    state.set_has_data(totals.seconds > 0);
    state.set_total_time(if totals.seconds < 60 {
        "0 min".into()
    } else if totals.seconds >= 10 * 3600 {
        format!("{} h", totals.seconds / 3600).into()
    } else {
        duration(totals.seconds as f64).into()
    });
    state.set_pages_per_session(if totals.sessions == 0 {
        "–".into()
    } else {
        ((totals.pages as f64 / totals.sessions as f64).round() as i64)
            .to_string()
            .into()
    });
    state.set_year(date(today).year().to_string().into());
    Ok(())
}

/// Wire the goal stepper, and start a fresh day at midnight if Livre is left
/// open (while the returned timer lives).
#[must_use]
pub fn install(ui: &AppWindow, paths: &AppPaths) -> Timer {
    let weak = ui.as_weak();
    let shown = Cell::new(today());
    let midnight = Timer::default();
    midnight.start(TimerMode::Repeated, Duration::from_secs(30), move || {
        if shown.replace(today()) != today()
            && let Some(ui) = weak.upgrade()
        {
            ui.invoke_refresh_requested();
        }
    });

    let weak = ui.as_weak();
    let paths = paths.clone();
    ui.global::<StatsState>().on_change_goal(move |step| {
        let Some(ui) = weak.upgrade() else { return };
        let path = paths.settings_file();
        let mut settings = Settings::load(&path);
        settings.stats.goal_minutes = next_goal(settings.stats.goal_minutes, step);
        if let Err(err) = settings.save(&path) {
            tracing::error!(%err, "could not save the reading goal");
        }
        ui.invoke_refresh_requested();
    });
    midnight
}

fn next_goal(goal: u32, step: i32) -> u32 {
    let next = if step > 0 {
        GOALS.iter().find(|&&g| g > goal)
    } else {
        GOALS.iter().rev().find(|&&g| g < goal)
    };
    next.copied().unwrap_or(goal)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(page: usize) -> Place {
        Place {
            page,
            total: 100,
            chapter_left: Some(9),
            last: page == 99,
        }
    }

    fn secs(t: &Tracker, now: Instant) -> u64 {
        t.active_at(now).as_secs()
    }

    #[test]
    fn time_stops_when_nothing_happens() {
        let start = Instant::now();
        let s = |n| start + Duration::from_secs(n);
        let mut t = Tracker::new(start);
        t.touch(s(60));
        assert_eq!(secs(&t, s(100)), 100);
        assert_eq!(secs(&t, s(3600)), 180); // 60 + two idle minutes
        t.touch(s(3600));
        assert_eq!(secs(&t, s(3610)), 190);
    }

    #[test]
    fn only_pages_read_through_count() {
        let start = Instant::now();
        let s = |n| start + Duration::from_secs(n);
        let mut t = Tracker::new(start);
        t.moved(s(0), at(10));
        t.moved(s(30), at(11)); // read
        t.moved(s(31), at(12)); // flipped
        t.moved(s(61), at(50)); // jumped
        t.moved(s(81), at(49)); // back
        t.moved(s(101), at(51)); // read, a spread
        t.moved(s(102), at(51)); // redrawn
        assert_eq!(t.pages, 3);
        assert!((t.speed_seconds - 50.0).abs() < 1e-6);
        assert!((t.speed_fraction - 0.03).abs() < 1e-9);
        // A new layout isn't reading.
        t.moved(
            s(130),
            Place {
                total: 80,
                ..at(41)
            },
        );
        assert_eq!(t.pages, 3);
    }

    #[test]
    fn finishing_takes_reading_not_skipping() {
        let start = Instant::now();
        let s = |n| start + Duration::from_secs(n);
        let mut t = Tracker::new(start);
        t.moved(s(0), at(10));
        assert!(!t.moved(s(60), at(99))); // scrubbed there
        t.moved(s(70), at(98));
        assert!(!t.moved(s(71), at(99))); // flipped
        t.moved(s(72), at(98));
        assert!(t.moved(s(90), at(99)));
    }

    #[test]
    fn time_left_wording() {
        let speed = (600.0, 0.1); // 60 s a page
        let left = |p| time_left(p, speed);
        assert_eq!(
            left(at(9)).unwrap(),
            "9 min left in chapter   ·   1 h 30 min left in book"
        );
        let last_page = Place {
            chapter_left: Some(0),
            ..at(39)
        };
        assert_eq!(
            left(last_page).unwrap(),
            "Last page in chapter   ·   1 h left in book"
        );
        let last_chapter = Place {
            chapter_left: Some(5),
            ..at(94)
        };
        assert_eq!(left(last_chapter).unwrap(), "5 min left in book");
        assert_eq!(left(at(99)), None);
        assert_eq!(time_left(at(9), (20.0, 0.1)), None); // too early to tell
        assert_eq!(time_left(at(9), (0.0, 0.0)), None);
    }

    #[test]
    fn time_left_on_home() {
        let speed = (600.0, 0.1);
        assert_eq!(book_left(0.5, speed).unwrap(), "50 min left");
        assert_eq!(book_left(0.0, (3600.0, 0.1)).unwrap(), "about 10 h left");
        assert_eq!(book_left(0.99, speed), None);
        assert_eq!(book_left(0.5, (10.0, 0.1)), None);
    }

    #[test]
    fn news_lines() {
        assert_eq!(note(30, "in all"), "");
        assert_eq!(note(4800, "in all"), "1 h 20 min in all");
        assert_eq!(
            finished_line("Emma", 1, 2026),
            "Emma   ·   1 book read in 2026"
        );
        let long = "É".repeat(60);
        assert!(finished_line(&long, 3, 2026).starts_with(&format!("{}…", "É".repeat(40))));
    }

    #[test]
    fn goal_steps_and_short_times() {
        assert_eq!((next_goal(10, 1), next_goal(10, -1)), (15, 5));
        assert_eq!((next_goal(5, -1), next_goal(180, 1)), (5, 180));
        assert_eq!(next_goal(25, 1), 30); // a hand-edited setting
        assert_eq!(short_time(0), "");
        assert_eq!(short_time(10), "<1m");
        assert_eq!(short_time(3900), "1.1h");
    }
}
