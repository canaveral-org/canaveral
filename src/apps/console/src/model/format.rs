//! Values written the way the interface shows them.

use std::time::{SystemTime, UNIX_EPOCH};

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// A Unix time as a date in UTC, such as "15 December 2026".
pub fn date(unix_seconds: u64) -> String {
    let (day, month, year) = calendar_date(unix_seconds);
    format!("{day} {month} {year}")
}

pub(crate) fn date_in_year(unix_seconds: u64, now: u64) -> String {
    let (day, month, year) = calendar_date(unix_seconds);
    if year == calendar_date(now).2 {
        format!("{day} {month}")
    } else {
        format!("{day} {month} {year}")
    }
}

fn calendar_date(unix_seconds: u64) -> (i64, &'static str, i64) {
    // Howard Hinnant's days-to-civil algorithm, for days since 1970-01-01.
    let days = (unix_seconds / 86_400) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (day, MONTHS[month as usize - 1], year)
}

/// A Unix time as a date and a time of day in UTC, such as
/// "15 December 2026, 14:05 UTC".
pub fn moment(unix_seconds: u64) -> String {
    format!("{}, {} UTC", date(unix_seconds), clock(unix_seconds))
}

/// A Unix time as hours and minutes in UTC.
pub(crate) fn clock(unix_seconds: u64) -> String {
    let minutes = unix_seconds / 60 % 1_440;
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

/// A size in bytes, such as "512 MB" or "1.5 GB". The Console says KB, MB and
/// GB everywhere. Each is 1024 of the one below, which the API calls KiB, MiB
/// and GiB.
pub fn bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return match bytes {
            1 => "1 byte".into(),
            bytes => format!("{bytes} bytes"),
        };
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let value = format!("{value:.1}");
    let value = value.strip_suffix(".0").unwrap_or(&value);
    format!("{value} {}", UNITS[unit])
}

/// A length of time in its two largest units, such as "1 day 2 hours".
pub fn duration(seconds: u64) -> String {
    let parts = [
        (seconds / 86_400, "day", "days"),
        (seconds / 3_600 % 24, "hour", "hours"),
        (seconds / 60 % 60, "minute", "minutes"),
        (seconds % 60, "second", "seconds"),
    ];
    let Some(first) = parts.iter().position(|(count, ..)| *count > 0) else {
        return "0 seconds".into();
    };
    parts[first..]
        .iter()
        .take(2)
        .filter(|(count, ..)| *count > 0)
        .map(|(count, one, many)| match count {
            1 => format!("1 {one}"),
            count => format!("{count} {many}"),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The time here, in seconds since 1970.
pub fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_secs())
}

/// How long ago something was, in its largest unit, such as "12 minutes ago".
pub fn ago(unix_seconds: u64) -> String {
    let seconds = now().saturating_sub(unix_seconds);
    // The clocks of the two machines may differ by a little.
    let time = duration(seconds.max(1));
    let words: Vec<_> = time.split(' ').take(2).collect();
    format!("{} ago", words.join(" "))
}

/// A recent time at a glance. Its exact date and time can still be read.
pub fn recent(unix_seconds: u64, now: u64) -> String {
    let elapsed = now.saturating_sub(unix_seconds);
    match elapsed {
        0..=59 => "Just now".into(),
        60..=3_599 => relative(elapsed / 60, "minute"),
        _ => match now / 86_400 - unix_seconds / 86_400 {
            0 => relative(elapsed / 3_600, "hour"),
            1 => "Yesterday".into(),
            days @ 2..=6 => relative(days, "day"),
            _ => date(unix_seconds),
        },
    }
}

fn relative(count: u64, unit: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural} ago")
}

/// Processor capacity in millicores, as CPUs, such as "0.5 CPU" or "1.5 CPUs".
pub fn cpu(millicores: u64) -> String {
    let (whole, part) = (millicores / 1000, millicores % 1000);
    let unit = match millicores {
        1..=1000 => "CPU",
        _ => "CPUs",
    };
    if part == 0 {
        return format!("{whole} {unit}");
    }
    let part = format!("{part:03}");
    format!("{whole}.{} {unit}", part.trim_end_matches('0'))
}

/// The units that a size may be written in, from the largest.
const SIZE_UNITS: [(&str, u64); 5] = [
    ("PB", 1 << 50),
    ("TB", 1 << 40),
    ("GB", 1 << 30),
    ("MB", 1 << 20),
    ("KB", 1 << 10),
];

/// The largest size the API accepts, 2^53 - 1 bytes.
pub const MAX_AMOUNT: u64 = 9_007_199_254_740_991;

/// A size in bytes, exactly, in the largest unit that divides it, such as
/// "8 GB" or "1536 bytes". [`parse_bytes`] reads it back.
pub fn exact_bytes(bytes: u64) -> String {
    if bytes > 0 {
        for (unit, size) in SIZE_UNITS {
            if bytes.is_multiple_of(size) {
                return format!("{} {unit}", bytes / size);
            }
        }
    }
    match bytes {
        1 => "1 byte".into(),
        bytes => format!("{bytes} bytes"),
    }
}

/// A size that a person typed: a whole number of bytes, or a number with a
/// unit, such as "8 GB", "1.5 MB" or "512". "8 GiB" is the same size, as the
/// command line tool writes it. The case of the unit does not matter. `None`
/// for anything else, for a size that is not a whole number of bytes, and for
/// one larger than the API accepts.
pub fn parse_bytes(text: &str) -> Option<u64> {
    let text = text.trim();
    let split = text
        .find(|character: char| !(character.is_ascii_digit() || character == '.'))
        .unwrap_or(text.len());
    let (number, unit) = (&text[..split], text[split..].trim());
    let size = match unit.to_ascii_lowercase().as_str() {
        "" | "b" | "byte" | "bytes" => 1,
        unit => {
            let unit = unit.replacen("ib", "b", 1);
            SIZE_UNITS
                .iter()
                .find(|(name, _)| name.to_ascii_lowercase() == unit)?
                .1
        }
    };
    let (whole, part) = number.split_once('.').unwrap_or((number, ""));
    if whole.is_empty() || number.ends_with('.') || part.len() > 18 {
        return None;
    }
    let whole: u128 = whole.parse().ok()?;
    let (part, scale) = if part.is_empty() {
        (0, 1)
    } else {
        (part.parse::<u128>().ok()?, 10_u128.pow(part.len() as u32))
    };
    let size = u128::from(size);
    // Only a whole number of bytes.
    if part * size % scale != 0 {
        return None;
    }
    let bytes = whole.checked_mul(size)? + part * size / scale;
    u64::try_from(bytes)
        .ok()
        .filter(|bytes| *bytes <= MAX_AMOUNT)
}

/// CPUs that a person typed, such as "0.25" or "2", in thousandths.
pub fn parse_cpus(text: &str) -> Option<u64> {
    let text = text.trim();
    let (whole, part) = text.split_once('.').unwrap_or((text, ""));
    let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    if whole.is_empty() || text.ends_with('.') || part.len() > 3 || !digits(whole) || !digits(part)
    {
        return None;
    }
    let part: u64 = format!("{part:0<3}").parse().ok()?;
    let millicores = whole
        .parse::<u64>()
        .ok()?
        .checked_mul(1000)?
        .checked_add(part)?;
    (0..=MAX_AMOUNT).contains(&millicores).then_some(millicores)
}

/// CPU amount in cores, preserving every thousandth.
pub fn exact_cpus(cpu: u64) -> String {
    let part = format!("{:03}", cpu % 1000);
    match part.trim_end_matches('0') {
        "" => (cpu / 1000).to_string(),
        part => format!("{}.{part}", cpu / 1000),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_have_the_units_that_people_know() {
        assert_eq!(bytes(0), "0 bytes");
        assert_eq!(bytes(1), "1 byte");
        assert_eq!(bytes(1023), "1023 bytes");
        assert_eq!(bytes(1536), "1.5 KB");
        assert_eq!(bytes(512 << 20), "512 MB");
        assert_eq!(bytes(10 << 20 | 1), "10 MB");
        assert_eq!(bytes(1536 << 20), "1.5 GB");
        assert_eq!(bytes(3 << 50), "3 PB");
        assert_eq!(exact_bytes(1280 << 20), "1280 MB");
    }

    #[test]
    fn durations_name_their_two_largest_units() {
        assert_eq!(duration(0), "0 seconds");
        assert_eq!(duration(1), "1 second");
        assert_eq!(duration(61), "1 minute 1 second");
        assert_eq!(duration(3_600), "1 hour");
        assert_eq!(duration(93_784), "1 day 2 hours");
        assert_eq!(duration(86_400 + 59), "1 day");
    }

    #[test]
    fn dates_are_written_out_in_utc() {
        assert_eq!(date(0), "1 January 1970");
        assert_eq!(date(951_782_400), "29 February 2000");
        assert_eq!(date(1_765_756_800), "15 December 2025");
        assert_eq!(date(1_798_761_599), "31 December 2026");
        assert_eq!(date(1_798_761_600), "1 January 2027");
        assert_eq!(moment(1_765_756_800), "15 December 2025, 00:00 UTC");
        assert_eq!(moment(1_765_843_199), "15 December 2025, 23:59 UTC");
    }

    #[test]
    fn recent_times_change_from_minutes_to_dates() {
        let now = 1_798_761_600 + 10 * 3_600;
        assert_eq!(recent(now + 4, now), "Just now");
        assert_eq!(recent(now - 12 * 60, now), "12 minutes ago");
        assert_eq!(recent(now - 3_600, now), "1 hour ago");
        assert_eq!(recent(now - 86_400, now), "Yesterday");
        assert_eq!(recent(now - 3 * 86_400, now), "3 days ago");
        assert_eq!(recent(now - 7 * 86_400, now), "25 December 2026");
    }

    #[test]
    fn processors_are_counted_in_cpus() {
        assert_eq!(cpu(0), "0 CPUs");
        assert_eq!(cpu(1000), "1 CPU");
        assert_eq!(cpu(4000), "4 CPUs");
        assert_eq!(cpu(1500), "1.5 CPUs");
        assert_eq!(cpu(250), "0.25 CPU");
        assert_eq!(cpu(1), "0.001 CPU");
    }

    #[test]
    fn exact_sizes_read_back() {
        for (bytes, text) in [
            (0, "0 bytes"),
            (1, "1 byte"),
            (1536, "1536 bytes"),
            (8 << 30, "8 GB"),
            (3 << 20, "3 MB"),
            (5 << 50, "5 PB"),
        ] {
            assert_eq!(exact_bytes(bytes), text);
            assert_eq!(parse_bytes(text), Some(bytes), "{text}");
        }
    }

    #[test]
    fn typed_sizes_take_units_with_and_without_an_i() {
        assert_eq!(parse_bytes("512"), Some(512));
        assert_eq!(parse_bytes(" 8 gib "), Some(8 << 30));
        assert_eq!(parse_bytes("8GiB"), Some(8 << 30));
        assert_eq!(parse_bytes("8 GB"), Some(8 << 30));
        assert_eq!(parse_bytes("1.5 MiB"), Some(1536 << 10));
        assert_eq!(parse_bytes("2 KiB"), Some(2048));
        assert_eq!(parse_bytes("9007199254740991"), Some(MAX_AMOUNT));
        for text in [
            "",
            "GB",
            "8 iB",
            "8 giga",
            "-1",
            "1.5",
            "0.1 KiB",
            "8.",
            "1.2.3 MiB",
            "9007199254740992",
            "8 PiB 1",
        ] {
            assert_eq!(parse_bytes(text), None, "{text}");
        }
    }
}
