//! Validate event times without reading the clock or rewriting their offsets.

fn digits(text: &str, width: usize) -> Option<i32> {
    if text.len() != width || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn hour_minute(text: &str) -> Option<i32> {
    let (hour, minute) = text.split_once(':')?;
    let hour = digits(hour, 2)?;
    let minute = digits(minute, 2)?;
    (hour < 24 && minute < 60).then_some(hour * 60 + minute)
}

pub(super) fn rfc3339(text: &str) -> Option<()> {
    let (date, time) = text.split_once(['T', 't'])?;
    let (year, rest) = date.split_once('-')?;
    let (month, day) = rest.split_once('-')?;
    let year = digits(year, 4)?;
    let day = digits(day, 2)?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let last = match digits(month, 2)? {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return None,
    };
    if !(1..=last).contains(&day) {
        return None;
    }

    let (clock, zone) = time.split_at_checked(time.find(['Z', 'z', '+', '-'])?)?;
    let offset = match zone {
        "Z" | "z" => 0,
        _ if zone.starts_with('+') => hour_minute(&zone[1..])?,
        _ if zone.starts_with('-') => -hour_minute(&zone[1..])?,
        _ => return None,
    };
    let (hm, seconds) = clock.rsplit_once(':')?;
    let utc_minute = hour_minute(hm)? - offset;
    let seconds = match seconds.split_once('.') {
        Some((_, "")) => return None,
        Some((whole, fraction)) if fraction.bytes().all(|b| b.is_ascii_digit()) => whole,
        Some(_) => return None,
        None => seconds,
    };
    // A leap second can occur only in the final UTC minute of a month.
    // Check its position, not whether one was proclaimed for this date.
    match digits(seconds, 2)? {
        0..=59 => Some(()),
        60 if (day == last && utc_minute == 1439) || (day == 1 && utc_minute == -1) => Some(()),
        _ => None,
    }
}
