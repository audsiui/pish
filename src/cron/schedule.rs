use anyhow::{Context, Result, bail};
use chrono::{
    DateTime, Duration as ChronoDuration, Local, NaiveDate, NaiveDateTime, Offset, TimeZone, Utc,
};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use std::str::FromStr;
use std::time::Duration;

/// Upper bound accepted by `interval_schedule`; chrono can represent a wider
/// range, but rejecting absurd input keeps the stored schedule and the
/// next-run arithmetic from wrapping or panicking.
const MAX_INTERVAL_SECONDS: u64 = i64::MAX as u64 / 1000;

/// How a job's schedule is interpreted. `Local` means "whatever the OS local
/// zone is"; it is deliberately not faked into an IANA name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobZone {
    Iana(Tz),
    Local,
}

impl JobZone {
    /// Build a zone from a configured IANA name (empty/None = system local).
    pub fn from_config(timezone: Option<&str>) -> Result<Self> {
        match timezone.map(str::trim).filter(|value| !value.is_empty()) {
            Some(name) => name.parse::<Tz>().map(Self::Iana).map_err(|_| {
                anyhow::anyhow!("未知时区 {name}（需要 IANA 名称，例如 Asia/Shanghai）")
            }),
            None => Ok(Self::Local),
        }
    }

    /// Render an absolute instant as RFC3339 in this zone.
    pub fn render(self, instant: DateTime<Utc>) -> String {
        match self {
            Self::Iana(tz) => instant.with_timezone(&tz).to_rfc3339(),
            Self::Local => instant.with_timezone(&Local).to_rfc3339(),
        }
    }

    /// UTC offset in seconds that this zone applies at `instant`.
    pub fn offset_seconds(self, instant: DateTime<Utc>) -> i32 {
        match self {
            Self::Iana(tz) => tz
                .offset_from_utc_datetime(&instant.naive_utc())
                .fix()
                .local_minus_utc(),
            Self::Local => instant
                .with_timezone(&Local)
                .offset()
                .fix()
                .local_minus_utc(),
        }
    }

    /// Interpret a wall-clock time in this zone (earliest match on DST folds).
    pub fn local_to_utc(self, naive: NaiveDateTime) -> Option<DateTime<Utc>> {
        match self {
            Self::Iana(tz) => match tz.from_local_datetime(&naive) {
                chrono::LocalResult::Single(time) => Some(time.with_timezone(&Utc)),
                chrono::LocalResult::Ambiguous(earlier, _) => Some(earlier.with_timezone(&Utc)),
                chrono::LocalResult::None => None,
            },
            Self::Local => match Local.from_local_datetime(&naive) {
                chrono::LocalResult::Single(time) => Some(time.with_timezone(&Utc)),
                chrono::LocalResult::Ambiguous(earlier, _) => Some(earlier.with_timezone(&Utc)),
                chrono::LocalResult::None => None,
            },
        }
    }

    /// Human-readable run time used in the cron prompt header.
    pub fn format_run_time(self, instant: DateTime<Utc>) -> String {
        let offset = offset_seconds_label(self.offset_seconds(instant));
        match self {
            Self::Iana(tz) => {
                let local = instant.with_timezone(&tz);
                format!(
                    "{}, {} (UTC{offset})",
                    local.format("%A, %Y-%m-%d %H:%M"),
                    local.format("%Z")
                )
            }
            Self::Local => {
                let local = instant.with_timezone(&Local);
                format!(
                    "{}, {} (UTC{offset})",
                    local.format("%A, %Y-%m-%d %H:%M"),
                    local.format("%Z")
                )
            }
        }
    }

    /// Next cron occurrence strictly after `after`, as an absolute instant.
    pub fn next_cron(self, expr: &str, after: DateTime<Utc>) -> Result<Option<DateTime<Utc>>> {
        let cron = croner::Cron::from_str(expr)
            .with_context(|| format!("无法解析 cron 表达式: {expr}"))?;
        let next = match self {
            Self::Iana(tz) => cron
                .find_next_occurrence(&after.with_timezone(&tz), false)?
                .with_timezone(&Utc),
            Self::Local => cron
                .find_next_occurrence(&after.with_timezone(&Local), false)?
                .with_timezone(&Utc),
        };
        Ok(Some(next))
    }

    /// Next cron occurrence after `after` used only to measure the period.
    pub fn cron_period_seconds(self, expr: &str, after: DateTime<Utc>) -> Option<i64> {
        let first = self.next_cron(expr, after).ok().flatten()?;
        let second = self.next_cron(expr, first).ok().flatten()?;
        Some((second - first).num_seconds())
    }
}

fn offset_seconds_label(offset: i32) -> String {
    let sign = if offset < 0 { '-' } else { '+' };
    let abs = offset.abs();
    format!("{sign}{:02}:{:02}", abs / 3600, (abs % 3600) / 60)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Schedule {
    /// One absolute instant (RFC3339).
    Once { run_at: String, display: String },
    /// Fixed interval in seconds.
    Interval { seconds: u64, display: String },
    /// cron expression.
    Cron { expr: String, display: String },
}

impl Schedule {
    pub fn display(&self) -> &str {
        match self {
            Self::Once { display, .. }
            | Self::Interval { display, .. }
            | Self::Cron { display, .. } => display,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Once { .. } => "once",
            Self::Interval { .. } => "interval",
            Self::Cron { .. } => "cron",
        }
    }

    pub fn is_once(&self) -> bool {
        matches!(self, Self::Once { .. })
    }

    pub fn expr(&self) -> Option<&str> {
        match self {
            Self::Cron { expr, .. } => Some(expr),
            _ => None,
        }
    }

    /// Compact fingerprint used to detect a schedule edit between scan and dispatch.
    pub fn fingerprint(&self) -> String {
        match self {
            Self::Once { run_at, .. } => format!("once:{run_at}"),
            Self::Interval { seconds, .. } => format!("interval:{seconds}"),
            Self::Cron { expr, .. } => format!("cron:{expr}"),
        }
    }

    /// Approximate period in seconds, used for grace windows and retry parking.
    pub fn period_seconds(&self, zone: JobZone) -> i64 {
        match self {
            Self::Once { .. } => 0,
            Self::Interval { seconds, .. } => *seconds as i64,
            Self::Cron { expr, .. } => zone.cron_period_seconds(expr, Utc::now()).unwrap_or(3600),
        }
    }
}

/// Parse a user-supplied schedule. `zone` interprets timezone-less ISO input.
pub fn parse_schedule(input: &str, zone: JobZone) -> Result<Schedule> {
    let input = input.trim();
    if input.is_empty() {
        bail!("schedule 不能为空");
    }
    let original = input;
    let lower = input.to_ascii_lowercase();
    let is_every = lower.starts_with("every ");
    let rest = if is_every {
        input[6..].trim()
    } else {
        lower.as_str()
    };

    // Hermes 风格自然语言："every monday 9am" / "weekdays at 9am" / "monday, wednesday at 9am".
    if let Some(expression) = natural_to_cron(rest) {
        let display = expression.clone();
        return Ok(Schedule::Cron {
            expr: expression,
            display,
        });
    }

    // "every 2h" / "every 30m" 是循环 interval。
    if is_every {
        let duration = parse_duration(rest).with_context(|| format!("无法解析间隔: {rest}"))?;
        return interval_schedule(duration);
    }

    // 5 段及以上交给 croner；支持 MON/JAN 等命名。
    if input.split_whitespace().count() >= 5 {
        let cron = croner::Cron::from_str(input)
            .with_context(|| format!("无法解析 cron 表达式: {input}"))?;
        let expr = cron.pattern.to_string();
        let display = original.to_string();
        return Ok(Schedule::Cron { expr, display });
    }

    // ISO 时间：带时区、无时区、date-only 都接受；无时区按 zone 解释。
    if let Some(time) = parse_once(input, zone) {
        return once_schedule(time, zone);
    }

    // Hermes 的 "in 30m" 是一次性延时（按绝对时间加）。
    if let Some(rest) = lower.strip_prefix("in ") {
        let duration =
            parse_duration(rest.trim()).with_context(|| format!("无法解析延时: {rest}"))?;
        let delta = ChronoDuration::from_std(duration)?;
        return once_schedule(Utc::now() + delta, zone);
    }

    // 裸 duration："30m" / "hour" / "2 hours" 是循环 interval。
    if let Some(duration) = parse_duration(input) {
        return interval_schedule(duration);
    }

    bail!(
        "无法解析 schedule: {original}。支持：5 段 cron（如 `0 9 * * *`）、ISO 时间（如 `2026-02-03T14:00:00`）、间隔（如 `30m` / `every 2h` / `in 30m`）、自然语言（如 `every monday 9am` / `weekdays at 9am`）"
    )
}

fn interval_schedule(duration: Duration) -> Result<Schedule> {
    let seconds = duration.as_secs();
    if seconds == 0 {
        bail!("间隔必须大于 0");
    }
    if seconds > MAX_INTERVAL_SECONDS {
        bail!("间隔过大");
    }
    let display = format!("every {}", interval_unit(seconds));
    Ok(Schedule::Interval { seconds, display })
}

fn once_schedule(at: DateTime<Utc>, zone: JobZone) -> Result<Schedule> {
    let display = match zone {
        JobZone::Iana(tz) => format!("once at {}", at.with_timezone(&tz).format("%Y-%m-%d %H:%M")),
        JobZone::Local => format!(
            "once at {}",
            at.with_timezone(&Local).format("%Y-%m-%d %H:%M")
        ),
    };
    Ok(Schedule::Once {
        run_at: at.to_rfc3339(),
        display,
    })
}

fn interval_unit(seconds: u64) -> String {
    for (unit, size) in [("d", 86_400), ("h", 3_600), ("m", 60)] {
        if seconds.is_multiple_of(size) {
            return format!("{}{unit}", seconds / size);
        }
    }
    format!("{seconds}s")
}

/// Parse a duration such as `30m`, `every 2h`, `2 hours`, `hour`.
pub fn parse_duration(input: &str) -> Option<Duration> {
    let input = input.trim().to_ascii_lowercase();
    let input = input
        .strip_prefix("every ")
        .unwrap_or(input.as_str())
        .trim();
    let digit_end = input
        .char_indices()
        .find(|(_, ch)| !ch.is_ascii_digit())
        .map(|(index, _)| index)
        .unwrap_or(input.len());
    let value: u64 = if digit_end == 0 {
        1
    } else {
        input[..digit_end].parse().ok()?
    };
    let unit = input[digit_end..].trim();
    let seconds = match unit {
        "s" | "sec" | "secs" | "second" | "seconds" => 1,
        "m" | "min" | "mins" | "minute" | "minutes" => 60,
        "h" | "hr" | "hrs" | "hour" | "hours" => 60 * 60,
        "d" | "day" | "days" => 24 * 60 * 60,
        _ => return None,
    };
    Some(Duration::from_secs(value.saturating_mul(seconds)))
}

fn natural_to_cron(rest: &str) -> Option<String> {
    let normalized = rest.to_ascii_lowercase().replace(',', " ");
    let tokens = normalized.split_whitespace().collect::<Vec<_>>();
    if tokens.is_empty() {
        return None;
    }

    let mut index = 0;
    let dow = if let Some(keyword) = day_keyword(tokens[0]) {
        index = 1;
        keyword.to_string()
    } else {
        let mut days: Vec<&'static str> = Vec::new();
        while index < tokens.len() {
            if tokens[index] == "and" {
                index += 1;
                continue;
            }
            let Some(day) = weekday_to_cron(tokens[index]) else {
                break;
            };
            if !days.contains(&day) {
                days.push(day);
            }
            index += 1;
        }
        if days.is_empty() {
            return None;
        }
        days.join(",")
    };

    let mut time_tokens = &tokens[index..];
    if time_tokens.first().is_some_and(|token| *token == "at") {
        time_tokens = &time_tokens[1..];
    }
    if time_tokens.is_empty() {
        return None;
    }
    let (hour, minute) = parse_clock_time(&time_tokens.join(" "))?;
    Some(format!("{minute} {hour} * * {dow}"))
}

fn day_keyword(token: &str) -> Option<&'static str> {
    match token {
        "day" | "daily" | "everyday" => Some("*"),
        "weekday" | "weekdays" => Some("1-5"),
        "weekend" | "weekends" => Some("0,6"),
        _ => None,
    }
}

fn weekday_to_cron(token: &str) -> Option<&'static str> {
    match token {
        "sunday" | "sun" => Some("0"),
        "monday" | "mon" => Some("1"),
        "tuesday" | "tue" | "tues" => Some("2"),
        "wednesday" | "wed" | "weds" => Some("3"),
        "thursday" | "thu" | "thur" | "thurs" => Some("4"),
        "friday" | "fri" => Some("5"),
        "saturday" | "sat" => Some("6"),
        _ => None,
    }
}

fn parse_clock_time(text: &str) -> Option<(u32, u32)> {
    let text = text.trim().to_ascii_lowercase().replace(' ', "");
    if text.is_empty() {
        return None;
    }
    if text == "noon" || text == "midday" {
        return Some((12, 0));
    }
    if text == "midnight" {
        return Some((0, 0));
    }

    let (text, meridiem) = if let Some(text) = text.strip_suffix("am") {
        (text, Some(false))
    } else if let Some(text) = text.strip_suffix("pm") {
        (text, Some(true))
    } else {
        (text.as_str(), None)
    };
    let (hour_text, minute_text) = text.split_once(':').unwrap_or((text, "0"));
    let mut hour: u32 = hour_text.parse().ok()?;
    let minute: u32 = minute_text.parse().ok()?;
    if let Some(pm) = meridiem {
        if !(1..=12).contains(&hour) {
            return None;
        }
        hour = hour % 12 + if pm { 12 } else { 0 };
    }
    if hour > 23 || minute > 59 {
        return None;
    }
    Some((hour, minute))
}

fn parse_once(input: &str, zone: JobZone) -> Option<DateTime<Utc>> {
    if let Ok(time) = DateTime::parse_from_rfc3339(input) {
        return Some(time.with_timezone(&Utc));
    }
    if let Ok(time) = DateTime::parse_from_str(input, "%Y-%m-%d %H:%M:%S%:z") {
        return Some(time.with_timezone(&Utc));
    }
    let naive = NaiveDateTime::parse_from_str(input, "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(input, "%Y-%m-%dT%H:%M:%S"))
        .or_else(|_| NaiveDateTime::parse_from_str(input, "%Y-%m-%dT%H:%M"))
        .or_else(|_| NaiveDateTime::parse_from_str(input, "%Y-%m-%d %H:%M:%S"))
        .or_else(|_| NaiveDateTime::parse_from_str(input, "%Y-%m-%d %H:%M"))
        .ok()
        .or_else(|| {
            NaiveDate::parse_from_str(input, "%Y-%m-%d")
                .ok()
                .and_then(|date| date.and_hms_opt(0, 0, 0))
        })?;
    zone.local_to_utc(naive)
}

/// Compute the next absolute run time for a schedule, rendered in `zone`.
pub fn compute_next_run(
    schedule: &Schedule,
    last_run_at: Option<&str>,
    zone: JobZone,
) -> Result<Option<String>> {
    match schedule {
        Schedule::Once { run_at, .. } => {
            if last_run_at.is_some() {
                return Ok(None);
            }
            let at = DateTime::parse_from_rfc3339(run_at)
                .with_context(|| format!("一次性时间格式非法: {run_at}"))?
                .with_timezone(&Utc);
            if Utc::now() <= at + ChronoDuration::seconds(120) {
                Ok(Some(run_at.clone()))
            } else {
                Ok(None)
            }
        }
        Schedule::Interval { seconds, .. } => {
            let base = parse_instant(last_run_at).unwrap_or_else(Utc::now);
            let seconds = i64::try_from(*seconds).context("间隔过大")?;
            let delta = ChronoDuration::try_seconds(seconds).context("间隔过大")?;
            let next = base
                .checked_add_signed(delta)
                .context("间隔超出可表示的时间范围")?;
            Ok(Some(zone.render(next)))
        }
        Schedule::Cron { expr, .. } => {
            let base = parse_instant(last_run_at).unwrap_or_else(Utc::now);
            Ok(zone.next_cron(expr, base)?.map(|next| zone.render(next)))
        }
    }
}

/// Parse a stored RFC3339 timestamp into an absolute instant.
pub fn parse_instant(value: Option<&str>) -> Option<DateTime<Utc>> {
    let value = value?.trim();
    if value.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

/// Grace window before a due job counts as missed instead of late.
pub fn grace_seconds(grace_minutes: Option<u32>, schedule: &Schedule, zone: JobZone) -> i64 {
    if let Some(minutes) = grace_minutes {
        return i64::from(minutes) * 60;
    }
    let period = schedule.period_seconds(zone);
    if period <= 0 {
        return 0;
    }
    (period / 2).clamp(120, 7200)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_forms_match_hermes() {
        let zone = JobZone::Local;
        for input in [
            "*/5 * * * *",
            "0 9 * * MON",
            "30m",
            "every 2h",
            "hour",
            "2 hours",
            "in 30m",
            "2026-12-02T15:00:00+08:00",
            "2026-12-02T15:00:00",
            "2026-12-02",
            "every monday 9am",
            "weekdays at 9am",
        ] {
            assert!(parse_schedule(input, zone).is_ok(), "{input}");
        }
        assert!(matches!(
            parse_schedule("every monday 9am", zone),
            Ok(Schedule::Cron { expr, .. }) if expr == "0 9 * * 1"
        ));
        assert!(matches!(
            parse_schedule("weekdays at 9am", zone),
            Ok(Schedule::Cron { expr, .. }) if expr == "0 9 * * 1-5"
        ));
        assert_eq!(parse_duration("30m"), Some(Duration::from_secs(30 * 60)));
        assert_eq!(
            parse_duration("every 2h"),
            Some(Duration::from_secs(2 * 60 * 60))
        );
        assert_eq!(parse_duration("hour"), Some(Duration::from_secs(60 * 60)));
        assert_eq!(
            parse_duration("2 hours"),
            Some(Duration::from_secs(2 * 60 * 60))
        );
        assert!(parse_schedule("每天", zone).is_err());
        assert!(parse_schedule("30分钟", zone).is_err());
        assert!(parse_duration("每天").is_none());
        assert!(parse_schedule("0m", zone).is_err());
    }

    #[test]
    fn absurd_interval_is_rejected_without_panicking() {
        let zone = JobZone::Local;
        assert!(parse_schedule("18446744073709551615s", zone).is_err());
        let schedule = Schedule::Interval {
            seconds: MAX_INTERVAL_SECONDS,
            display: String::new(),
        };
        let err = compute_next_run(&schedule, None, zone).unwrap_err();
        assert!(err.to_string().contains("间隔"), "{err}");
    }

    #[test]
    fn compute_next_run_uses_iana_zone() {
        let zone = JobZone::from_config(Some("Asia/Shanghai")).unwrap();
        let schedule = parse_schedule("0 9 * * *", zone).unwrap();
        let after = "2026-01-01T00:00:00Z";
        let next = compute_next_run(&schedule, Some(after), zone)
            .unwrap()
            .unwrap();
        assert_eq!(next, "2026-01-01T09:00:00+08:00");
    }

    #[test]
    fn relative_one_shot_is_normalized() {
        let zone = JobZone::Local;
        let parsed = parse_schedule("in 30m", zone).unwrap();
        let Schedule::Once { run_at, .. } = &parsed else {
            panic!("in 30m should be once");
        };
        let stored = run_at.clone();
        let reparsed = parse_schedule(&stored, zone).unwrap();
        let Schedule::Once { run_at, .. } = &reparsed else {
            panic!("normalized schedule is not once");
        };
        assert!(
            compute_next_run(
                &Schedule::Once {
                    run_at: run_at.clone(),
                    display: String::new()
                },
                Some(&Utc::now().to_rfc3339()),
                zone
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn interval_display_picks_whole_units() {
        let zone = JobZone::Local;
        assert_eq!(parse_schedule("30m", zone).unwrap().display(), "every 30m");
        assert_eq!(parse_schedule("2h", zone).unwrap().display(), "every 2h");
        assert_eq!(parse_schedule("1d", zone).unwrap().display(), "every 1d");
        assert_eq!(parse_schedule("45s", zone).unwrap().display(), "every 45s");
    }

    #[test]
    fn grace_defaults_follow_the_period() {
        let zone = JobZone::Local;
        let interval = parse_schedule("5m", zone).unwrap();
        assert_eq!(grace_seconds(None, &interval, zone), 150);
        assert_eq!(grace_seconds(Some(0), &interval, zone), 0);
        assert_eq!(grace_seconds(Some(30), &interval, zone), 1800);
        let once = parse_schedule("in 30m", zone).unwrap();
        assert_eq!(grace_seconds(None, &once, zone), 0);
    }
}
