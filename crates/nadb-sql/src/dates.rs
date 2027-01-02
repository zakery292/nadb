//! MySQL's date and time functions. Dates are text in nadb ("2026-03-29",
//! "2026-03-29 01:02:03.456"), so these read text and answer text; what
//! cannot be read as a date answers NULL, as in MySQL. The session's time
//! zone is `zone::offset`.

use crate::value::Value;

const DAY: i64 = 86_400_000_000; // microseconds
/// UNIX_TIMESTAMP of a time in UTC.
pub(crate) const UNIX_OF_UTC: &str = "\u{1}unix";

/// UTC in the session's time zone, in microseconds, and back.
fn to_local(us: i64) -> i64 {
    crate::tz::local_us(us, crate::zone::offset())
}
fn to_utc(us: i64) -> i64 {
    crate::tz::utc_us(us, crate::zone::offset())
}

const EPOCH: i64 = 719_528; // TO_DAYS('1970-01-01')

#[derive(Clone, Copy, Debug, PartialEq)]
struct Dt {
    y: i64,
    m: i64,
    d: i64,
    /// Time of day in microseconds.
    t: i64,
    /// Written with a time, and with this many digits of a second.
    timed: bool,
    fsp: usize,
}

pub(crate) fn days_of(y: i64, m: i64, d: i64) -> i64 {
    // Days since 1970-01-01 (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

pub(crate) fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, doy - (153 * mp + 2) / 5 + 1)
}

fn leap(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

pub(crate) fn month_len(y: i64, m: i64) -> i64 {
    match m {
        2 => 28 + i64::from(leap(y)),
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// The leading number of `b`, at most `max` digits, and the rest.
fn number(b: &[u8], max: usize) -> Option<(i64, &[u8])> {
    let n = b.iter().take(max).take_while(|c| c.is_ascii_digit()).count();
    if n == 0 {
        return None;
    }
    Some((b[..n].iter().fold(0, |v, c| v * 10 + i64::from(c - b'0')), &b[n..]))
}

/// The digits after a point as microseconds, how many there were (at most
/// 6; a seventh rounds), and the rest.
fn fraction(b: &[u8]) -> (i64, usize, &[u8]) {
    let n = b.iter().take_while(|c| c.is_ascii_digit()).count();
    let mut us = 0;
    for i in 0..6 {
        us = us * 10 + b[..n].get(i).map_or(0, |c| i64::from(c - b'0'));
    }
    if n > 6 && b[6] >= b'5' {
        us += 1;
    }
    (us, n.min(6), &b[n..])
}

impl Dt {
    fn parse(v: &Value) -> Option<Dt> {
        Dt::parse_all(&v.to_text()?).map(|x| x.0)
    }
    /// The date `s` starts with, and whether that is all of it.
    fn parse_all(s: &str) -> Option<(Dt, bool)> {
        Self::parse_parts(s, true)
    }
    fn parse_parts(s: &str, calendar: bool) -> Option<(Dt, bool)> {
        let b = s.trim_start().as_bytes();
        let digits = b.iter().take_while(|c| c.is_ascii_digit()).count();
        let two = |y: i64, n: usize| if n != 2 { y } else if y < 70 { 2000 + y } else { 1900 + y };
        let mut x = Dt { y: 0, m: 0, d: 0, t: 0, timed: false, fsp: 0 };
        let (mut hms, mut rest) = ([0i64; 3], &b[digits..]);
        if matches!(digits, 6 | 8 | 12 | 14) {
            // Without separators: [YY]YYMMDD[hhmmss].
            let yl = if digits % 4 == 0 && digits != 12 || digits == 14 { 4 } else { 2 };
            let part = |i: usize, n: usize| number(&b[i..i + n], n).map_or(0, |p| p.0);
            (x.y, x.m, x.d) = (two(part(0, yl), yl), part(yl, 2), part(yl + 2, 2));
            if digits > 8 {
                hms = [part(yl + 4, 2), part(yl + 6, 2), part(yl + 8, 2)];
                x.timed = true;
            }
        } else {
            let (y, r) = number(b, 4)?;
            let punct = |r: &[u8]| r.first().is_some_and(|c| c.is_ascii_punctuation());
            if !punct(r) {
                return None;
            }
            let (m, r) = number(&r[1..], 2)?;
            if !punct(r) {
                return None;
            }
            let (d, r) = number(&r[1..], 2)?;
            (x.y, x.m, x.d, rest) = (two(y, digits), m, d, r);
            let after = match rest.first() {
                Some(b'T') => Some(&rest[1..]),
                Some(c) if c.is_ascii_whitespace() => Some(rest.trim_ascii_start()),
                _ => None,
            };
            if let Some((h, mut r)) = after.and_then(|r| number(r, 2)) {
                (hms[0], x.timed) = (h, true);
                for p in &mut hms[1..] {
                    match r.strip_prefix(b":").and_then(|r| number(r, 2)) {
                        Some((n, r2)) => (*p, r) = (n, r2),
                        None => break,
                    }
                }
                rest = r;
            }
        }
        if x.m > 12 || x.d > 31 || calendar && x.m > 0 && x.d > month_len(x.y, x.m) || hms[0] > 23 || hms[1] > 59 || hms[2] > 59 {
            return None;
        }
        x.t = (hms[0] * 3600 + hms[1] * 60 + hms[2]) * 1_000_000;
        if x.timed {
            if let Some(f) = rest.strip_prefix(b".") {
                let (us, n, r) = fraction(f);
                (x.t, x.fsp, rest) = (x.t + us, n, r);
            }
            // An offset, +hh:mm: the time in the session's zone.
            if let [s @ (b'+' | b'-'), h1, h2, b':', m1, m2] = rest {
                if [h1, h2, m1, m2].iter().all(|c| c.is_ascii_digit()) {
                    let off = minutes(&String::from_utf8_lossy(rest))?;
                    let _ = s;
                    return Dt::at(to_local(x.micros()? - i64::from(off) * 60_000_000), true, x.fsp).map(|x| (x, true));
                }
            }
        }
        // (The seventh digit can carry into the next day.)
        if x.t >= DAY {
            x = Dt::at(x.micros()?, true, x.fsp)?;
        }
        Some((x, rest.trim_ascii().is_empty()))
    }
    /// Days since 1970, None for a date with a zero part.
    fn days(&self) -> Option<i64> {
        (self.m > 0 && self.d > 0).then(|| days_of(self.y, self.m, self.d))
    }
    fn micros(&self) -> Option<i64> {
        Some(self.days()? * DAY + self.t)
    }
    /// From microseconds since 1970; None outside the years 0 to 9999.
    fn at(us: i64, timed: bool, fsp: usize) -> Option<Dt> {
        let (y, m, d) = civil(us.div_euclid(DAY));
        (0..=9999).contains(&y).then_some(Dt { y, m, d, t: us.rem_euclid(DAY), timed, fsp })
    }
    fn date(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.y, self.m, self.d)
    }
    fn text(&self) -> String {
        if self.timed {
            format!("{} {}", self.date(), time_text(self.t, self.fsp))
        } else {
            self.date()
        }
    }
    /// 0 = Monday.
    fn weekday(&self) -> Option<i64> {
        Some((self.days()? + 3).rem_euclid(7))
    }
    fn day_of_year(&self) -> Option<i64> {
        Some(self.days()? - days_of(self.y, 1, 1) + 1)
    }
}

/// [-]hh:mm:ss[.frac] of microseconds (hours may pass 24).
fn time_text(us: i64, fsp: usize) -> String {
    let (n, s) = (us.abs(), us.abs() / 1_000_000);
    let mut o = format!("{}{:02}:{:02}:{:02}", if us < 0 { "-" } else { "" }, s / 3600, s / 60 % 60, s % 60);
    if fsp > 0 {
        o += &format!(".{:06}", n % 1_000_000)[..fsp + 1];
    }
    o
}

/// A TIME value in microseconds with its digits of a second: of a date with
/// time its time of day, else [-][days ]hh:mm[:ss[.frac]] or a number hhmmss.
fn time_of(v: &Value) -> Option<(i64, usize)> {
    time_all(v).map(|(t, fsp, _)| (t.clamp(-MAX_TIME, MAX_TIME), fsp))
}

/// As `time_of`, without a limit, and whether it is all of the text.
fn time_all(v: &Value) -> Option<(i64, usize, bool)> {
    let s = v.to_text()?;
    let s = s.trim();
    let (neg, body) = s.strip_prefix('-').map_or((false, s), |b| (true, b));
    let b = body.as_bytes();
    let digits = b.iter().take_while(|c| c.is_ascii_digit()).count();
    // A date and a time after a space; a date alone reads as the number it
    // starts with (2026 is 20 min 26 s), as in MySQL.
    if digits >= 12 || (2..=4).contains(&digits) && b.get(digits).is_some_and(|c| c.is_ascii_punctuation() && !matches!(c, b':' | b'.')) && body.contains(' ') {
        return Dt::parse_all(s).map(|(x, all)| (x.t, x.fsp, all));
    }
    // A number past 838:59:59 is none (a text says the most there is).
    let past = |n: f64| n.abs() >= 8_385_960.0;
    if match v {
        Value::Int(n) => n.unsigned_abs() > 8_385_959,
        Value::UInt(n) => *n > 8_385_959,
        Value::Dec(n, scale) => past(*n as f64 / 10f64.powi(i32::from(*scale))),
        Value::Float(f) => past(*f),
        _ => false,
    } {
        return None;
    }
    let (mut n, mut r) = number(b, 9)?;
    let mut hours = 0;
    if r.first() == Some(&b' ') {
        hours = n.min(1_000_000) * 24; // far out of range already
        (n, r) = number(r.trim_ascii_start(), 9)?;
    }
    let mut secs = if r.first() == Some(&b':') {
        let mut p = [0i64; 2];
        for x in &mut p {
            match r.strip_prefix(b":").and_then(|r| number(r, 2)) {
                Some((v, r2)) => (*x, r) = (v, r2),
                None => break,
            }
        }
        if p[0] > 59 || p[1] > 59 {
            return None;
        }
        n * 3600 + p[0] * 60 + p[1]
    } else if hours > 0 {
        n * 3600
    } else {
        if n % 100 > 59 || n / 100 % 100 > 59 {
            return None;
        }
        n / 10_000 * 3600 + n / 100 % 100 * 60 + n % 100
    };
    secs += hours * 3600;
    let (us, fsp, r) = r.strip_prefix(b".").map_or((0, 0, r), fraction);
    let t = secs * 1_000_000 + us;
    Some((if neg { -t } else { t }, fsp, r.trim_ascii().is_empty()))
}

const MAX_TIME: i64 = (838 * 3600 + 59 * 60 + 59) * 1_000_000;

/// A time zone as microseconds east: +hh:mm, or UTC. Names answer NULL, as
/// MySQL's without its time zone tables.
fn minutes(s: &str) -> Option<i32> {
    let (sign, r) = match s.as_bytes().first()? {
        b'+' => (1, &s[1..]),
        b'-' => (-1, &s[1..]),
        _ => return s.eq_ignore_ascii_case("SYSTEM").then_some(0),
    };
    let (h, m) = r.split_once(':')?;
    if h.is_empty() || h.len() > 2 || m.len() != 2 || !h.bytes().chain(m.bytes()).all(|c| c.is_ascii_digit()) {
        return None;
    }
    let min = sign * (h.parse::<i32>().ok()? * 60 + m.parse::<i32>().ok()?);
    (m < "60" && (-839..=840).contains(&min)).then_some(min)
}

/// A zone as CONVERT_TZ names it, for `tz::local`; None: there is none.
pub(crate) fn zone(s: &str) -> Result<Option<i32>, String> {
    match minutes(s) {
        Some(m) => Ok(Some(m)),
        None if s.is_empty() || s.starts_with(['+', '-']) => Ok(None),
        None => crate::tz::find(s),
    }
}

/// The moment a text with an offset (+01:00) names, in microseconds.
pub(crate) fn utc_of(t: &str) -> Option<i64> {
    let t = t.trim();
    let (head, off) = t.split_at_checked(t.len().checked_sub(6)?)?;
    let off = minutes(off).filter(|_| off.starts_with(['+', '-']))?;
    Some(Dt::parse(&Value::Text(head.into())).filter(|x| x.timed)?.micros()? - i64::from(off) * 60_000_000)
}

/// WEEK()'s number and the year it belongs to, as MySQL counts them.
/// `year`: weeks before the first belong to the year before (YEARWEEK).
fn week(x: &Dt, mode: i64, year: bool) -> Option<(i64, i64)> {
    let mode = mode & 7;
    let monday = mode & 1 != 0;
    let mut whole = mode & 2 != 0 || year;
    let first_full = (mode & 4 != 0) == monday;
    let day = x.days()?;
    let mut first = days_of(x.y, 1, 1);
    let mut wd = (first + EPOCH + 5 + i64::from(!monday)).rem_euclid(7);
    let mut y = x.y;
    let len = |y: i64| 365 + i64::from(leap(y));
    let late = |wd: i64| if first_full { wd != 0 } else { wd >= 4 };
    if x.m == 1 && x.d <= 7 - wd {
        if !whole && late(wd) {
            return Some((0, y));
        }
        whole = true;
        y -= 1;
        first -= len(y);
        wd = (wd + 53 * 7 - len(y)).rem_euclid(7);
    }
    let days = if late(wd) { day - (first + 7 - wd) } else { day - (first - wd) };
    if whole && days >= 52 * 7 {
        wd = (wd + len(y)) % 7;
        if !late(wd) {
            return Some((1, y + 1));
        }
    }
    Some((days / 7 + 1, y))
}

const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const DAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

fn format(x: &Dt, f: &str, locale: u8) -> Option<String> {
    // (Months from 1, in short from 13, days from Monday at 25 and 32.)
    let words = crate::rare::words(locale);
    let mut o = String::new();
    let mut it = f.chars();
    let (h, mi, s) = (x.t / 3_600_000_000, x.t / 60_000_000 % 60, x.t / 1_000_000 % 60);
    let h12 = (h + 11) % 12 + 1;
    while let Some(c) = it.next() {
        // Stop at the first overflowing field. The caller turns it into
        // warning 1301, even if millions of format fields remain.
        if o.len() > crate::packet::MAX {
            return Some(o);
        }
        if c != '%' {
            o.push(c);
            continue;
        }
        let Some(c) = it.next() else {
            o.push('%');
            break;
        };
        match c {
            'Y' => o += &format!("{:04}", x.y),
            'y' => o += &format!("{:02}", x.y % 100),
            'm' => o += &format!("{:02}", x.m),
            'c' => o += &x.m.to_string(),
            'M' => o += words[usize::try_from(x.m).ok().filter(|m| (1..=12).contains(m))?],
            'b' => o += words[12 + usize::try_from(x.m).ok().filter(|m| (1..=12).contains(m))?],
            'd' => o += &format!("{:02}", x.d),
            'e' => o += &x.d.to_string(),
            'D' => {
                let end = match x.d {
                    11..=13 => "th",
                    d => ["th", "st", "nd", "rd"].get((d % 10) as usize).copied().unwrap_or("th"),
                };
                o += &format!("{}{}", x.d, end);
            }
            'W' => o += words[25 + x.weekday()? as usize],
            'a' => o += words[32 + x.weekday()? as usize],
            'w' => o += &((x.weekday()? + 1) % 7).to_string(),
            'j' => o += &format!("{:03}", x.day_of_year()?),
            'H' => o += &format!("{:02}", h),
            'k' => o += &h.to_string(),
            'h' | 'I' => o += &format!("{:02}", h12),
            'l' => o += &h12.to_string(),
            'i' => o += &format!("{:02}", mi),
            's' | 'S' => o += &format!("{:02}", s),
            'f' => o += &format!("{:06}", x.t % 1_000_000),
            'p' => o += if h % 24 < 12 { "AM" } else { "PM" },
            'r' => o += &format!("{:02}:{:02}:{:02} {}", h12, mi, s, if h % 24 < 12 { "AM" } else { "PM" }),
            'T' => o += &format!("{:02}:{:02}:{:02}", h, mi, s),
            'U' => o += &format!("{:02}", week(x, 0, false)?.0),
            'u' => o += &format!("{:02}", week(x, 1, false)?.0),
            'V' => o += &format!("{:02}", week(x, 2, false)?.0),
            'v' => o += &format!("{:02}", week(x, 3, false)?.0),
            'X' => o += &format!("{:04}", week(x, 2, true)?.1),
            'x' => o += &format!("{:04}", week(x, 3, true)?.1),
            c => o.push(c),
        }
    }
    Some(o)
}

/// TO_DAYS. (MySQL's year 0 has no leap day: what comes before counts one more.)
fn day_number(x: &Dt) -> Option<i64> {
    match (x.y, x.m, x.d) {
        (0, 2, 29) => None,
        (0, 1 | 2, _) => Some(x.days()? + EPOCH + 1),
        _ => Some(x.days()? + EPOCH),
    }
}

/// TIME_FORMAT: a time has no day, month or week to name (NULL), and zeros
/// for the numbers of a date.
fn time_format(t: i64, f: &str) -> Option<String> {
    let mut it = f.chars();
    while let Some(c) = it.next() {
        if c == '%' && it.next().is_some_and(|c| "MbDWawjUuVvXx".contains(c)) {
            return None;
        }
    }
    let text = format(&Dt { y: 0, m: 0, d: 0, t: t.abs(), timed: true, fsp: 6 }, f, 0)?;
    Some(if t < 0 { format!("-{}", text) } else { text })
}

/// What a STR_TO_DATE format makes: a date, a time, its digits of a second.
pub fn format_makes(f: &str) -> (bool, bool, usize) {
    let (mut date, mut time, mut frac) = (false, false, 0);
    let mut it = f.chars();
    while let Some(c) = it.next() {
        if c == '%' {
            match it.next() {
                Some('f') => (time, frac) = (true, 6),
                Some('H' | 'k' | 'h' | 'I' | 'l' | 'i' | 's' | 'S' | 'p' | 'r' | 'T') => time = true,
                Some('%') | None => {}
                Some(_) => date = true,
            }
        }
    }
    (date, time, frac)
}

fn str_to_date(s: &str, f: &str) -> Result<Option<String>, String> {
    let (date, time, fsp) = format_makes(f);
    let expanded = f.replace("%T", "%H:%i:%s").replace("%r", "%h:%i:%s %p");
    let mut x = Dt { y: 0, m: 0, d: 0, t: 0, timed: time, fsp };
    let (mut h, mut mi, mut se, mut us, mut pm, mut yday) = (0, 0, 0, 0, None, None);
    let mut b = s.as_bytes();
    let mut it = expanded.chars();
    while let Some(c) = it.next() {
        if c.is_ascii_whitespace() {
            b = b.trim_ascii_start();
            continue;
        }
        if c != '%' {
            let mut buf = [0; 4];
            match b.trim_ascii_start().strip_prefix(c.encode_utf8(&mut buf).as_bytes()) {
                Some(r) => b = r,
                None => return Ok(None),
            }
            continue;
        }
        let Some(c) = it.next() else { return Ok(None) };
        b = b.trim_ascii_start();
        let name = |list: &[&str], short: bool| {
            list.iter().position(|n| {
                let n = if short { &n[..3] } else { n };
                b.len() >= n.len() && b[..n.len()].eq_ignore_ascii_case(n.as_bytes())
            })
        };
        let num = |n: usize| number(b, n);
        match c {
            'M' | 'b' => {
                let Some(i) = name(&MONTHS, c == 'b') else { return Ok(None) };
                (x.m, b) = (i as i64 + 1, &b[if c == 'b' { 3 } else { MONTHS[i].len() }..]);
            }
            'W' | 'a' => {
                let Some(i) = name(&DAYS, c == 'a') else { return Ok(None) };
                b = &b[if c == 'a' { 3 } else { DAYS[i].len() }..];
            }
            'p' => {
                pm = match b.get(..2) {
                    Some(p) if p.eq_ignore_ascii_case(b"AM") => Some(0),
                    Some(p) if p.eq_ignore_ascii_case(b"PM") => Some(12),
                    _ => return Ok(None),
                };
                b = &b[2..];
            }
            'f' => {
                let n = b.iter().take(6).take_while(|c| c.is_ascii_digit()).count();
                if n == 0 {
                    return Ok(None);
                }
                us = fraction(&b[..n]).0;
                b = &b[n..];
            }
            'Y' | 'y' | 'm' | 'c' | 'd' | 'e' | 'D' | 'H' | 'k' | 'h' | 'I' | 'l' | 'i' | 's' | 'S' | 'j' => {
                let Some((v, r)) = num(match c {
                    'Y' => 4,
                    'j' => 3,
                    _ => 2,
                }) else {
                    return Ok(None);
                };
                let short = b.len() - r.len() <= 2;
                b = r;
                match c {
                    'Y' | 'y' => x.y = if !short { v } else if v < 70 { 2000 + v } else { 1900 + v },
                    'm' | 'c' => x.m = v,
                    'd' | 'e' => x.d = v,
                    'D' => (x.d, b) = (v, b.get(2..).unwrap_or(&[])),
                    'i' => mi = v,
                    's' | 'S' => se = v,
                    'j' => yday = Some(v),
                    _ => {
                        if matches!(c, 'h' | 'I' | 'l') {
                            if !(1..=12).contains(&v) {
                                return Ok(None);
                            }
                            pm = pm.or(Some(0));
                        }
                        h = v;
                    }
                }
            }
            '%' => match b.strip_prefix(b"%") {
                Some(r) => b = r,
                None => return Ok(None),
            },
            c => return Err(format!("STR_TO_DATE with %{} is not supported yet", c)),
        }
    }
    if let Some(p) = pm {
        h = h % 12 + p;
    }
    if h > 23 || mi > 59 || se > 59 {
        return Ok(None);
    }
    x.t = (h * 3600 + mi * 60 + se) * 1_000_000 + us;
    if !date {
        return Ok(Some(time_text(x.t, fsp)));
    }
    if let Some(j) = yday {
        (x.y, x.m, x.d) = civil(days_of(x.y, 1, 1) + j - 1);
    }
    // (Zero parts are refused, as under MySQL's default sql_mode.)
    let bad = !(1..=12).contains(&x.m) || x.d < 1 || x.d > month_len(x.y, x.m);
    Ok((!bad).then(|| x.text()))
}

/// An interval as (months, microseconds, digits of a second it brings).
pub(crate) fn interval(v: &Value, unit: &str) -> Result<Option<(i64, i64, usize)>, String> {
    let sec = 1_000_000i64;
    let sizes: &[i64] = match unit {
        "microsecond" => &[1],
        "second" | "minute" | "hour" | "day" | "week" | "month" | "quarter" | "year" => &[],
        "second_microsecond" => &[sec, 1],
        "minute_microsecond" => &[60 * sec, sec, 1],
        "minute_second" => &[60 * sec, sec],
        "hour_microsecond" => &[3600 * sec, 60 * sec, sec, 1],
        "hour_second" => &[3600 * sec, 60 * sec, sec],
        "hour_minute" => &[3600 * sec, 60 * sec],
        "day_microsecond" => &[DAY, 3600 * sec, 60 * sec, sec, 1],
        "day_second" => &[DAY, 3600 * sec, 60 * sec, sec],
        "day_minute" => &[DAY, 3600 * sec, 60 * sec],
        "day_hour" => &[DAY, 3600 * sec],
        "year_month" => &[12, 1],
        u => return Err(format!("unknown interval unit {}", u)),
    };
    if v.is_null() {
        return Ok(None);
    }
    if sizes.len() > 1 {
        let s = v.to_text().unwrap_or_default();
        let mut parts: Vec<(i64, usize)> = Vec::new();
        for p in s.split(|c: char| !c.is_ascii_digit()).filter(|p| !p.is_empty()) {
            parts.push((p.parse().unwrap_or(0), p.len()));
        }
        parts.truncate(sizes.len());
        let mut total = 0i64;
        let skip = sizes.len() - parts.len(); // fewer parts are the last ones
        for (i, (n, len)) in parts.iter().enumerate() {
            let size = sizes[skip + i];
            // Microseconds are written as a fraction: .5 is half a second.
            let n = if size == 1 && unit.ends_with("microsecond") && *len < 6 { n * 10i64.pow(6 - *len as u32) } else { *n };
            total = total.saturating_add(n.saturating_mul(size));
        }
        if s.trim_start().starts_with('-') {
            total = -total;
        }
        let fsp = if unit.ends_with("microsecond") { 6 } else { 0 };
        return Ok(Some(if unit == "year_month" { (total, 0, 0) } else { (0, total, fsp) }));
    }
    if unit == "second" {
        let s = v.to_text().unwrap_or_default();
        let s = s.trim();
        if !s.contains(['e', 'E']) {
            let (neg, b) = s.strip_prefix('-').map_or((false, s), |b| (true, b));
            let whole = b.split('.').next().unwrap_or("");
            let w: i64 = whole.bytes().take_while(u8::is_ascii_digit).fold(0i64, |v, c| v.saturating_mul(10).saturating_add(i64::from(c - b'0')));
            let (us, n, _) = b.split_once('.').map_or((0, 0, &[][..]), |(_, f)| fraction(f.as_bytes()));
            let t = w.saturating_mul(sec).saturating_add(us);
            return Ok(Some((0, if neg { -t } else { t }, if matches!(v, Value::Text(_)) && n > 0 { 6 } else { n })));
        }
    }
    let n = match v {
        Value::Int(i) => *i,
        // Text is cut at its first character that is no digit; numbers round.
        Value::Text(s) => {
            let s = s.trim();
            let end = s.bytes().enumerate().take_while(|(i, c)| c.is_ascii_digit() || *i == 0 && matches!(c, b'-' | b'+')).count();
            s[..end].parse().unwrap_or(0)
        }
        v => v.as_f64().unwrap_or(0.0).round() as i64,
    };
    let us = |size: i64| (0, n.saturating_mul(size), 0);
    Ok(Some(match unit {
        "microsecond" => (0, n, 6),
        "second" => us(sec),
        "minute" => us(60 * sec),
        "hour" => us(3600 * sec),
        "day" => us(DAY),
        "week" => us(7 * DAY),
        "month" => (n, 0, 0),
        "quarter" => (n.saturating_mul(3), 0, 0),
        _ => (n.saturating_mul(12), 0, 0),
    }))
}

/// Units that keep a date a date.
pub fn whole_days(unit: &str) -> bool {
    matches!(unit, "day" | "week" | "month" | "quarter" | "year" | "year_month")
}

fn add(x: Dt, (months, us, fsp): (i64, i64, usize), timed: bool, sign: i64) -> Option<Dt> {
    x.days()?;
    let mut x = x;
    if months != 0 {
        let n = (x.y * 12 + x.m - 1).checked_add(sign.checked_mul(months)?)?;
        if !(0..=119_999).contains(&n) {
            return None;
        }
        (x.y, x.m) = (n / 12, n % 12 + 1);
        x.d = x.d.min(month_len(x.y, x.m));
    }
    if us != 0 {
        let t = x.micros()?.checked_add(sign.checked_mul(us)?)?;
        x = Dt { timed: x.timed, fsp: x.fsp, ..Dt::at(t, true, 0)? };
    }
    x.timed |= timed;
    x.fsp = x.fsp.max(fsp);
    Some(x)
}

/// A numeric constant compared to a date field can be packed even
/// with a day beyond the end of the month. A DATE field drops the
/// time. A number outside the packed format stays a number.
pub(crate) fn comparison_date(n: &str, k: &crate::value::Kind) -> Option<String> {
    use crate::value::Kind;
    let whole = n.split_once('.').map_or(n, |x| x.0);
    if !like_a_date(whole) { return None; }
    let fsp = if let Kind::DateTime { fsp } = k { Some(*fsp) } else { None };
    if whole == "0" { return Some(zero_date(fsp)); }
    let (d, _) = Dt::parse_parts(n, false)?;
    Some(match fsp {
        None => d.date(),
        Some(f) => Dt { timed: true, fsp: usize::from(f).max(d.fsp), ..d }.text(),
    })
}

/// Numeric IN members are read independently. Short DATEs are
/// YYMMDD with leading zeroes (5 is 2000-00-05). A DATETIME also
/// checks a nonzero fraction supplied without a time of day.
pub(crate) fn list_date(n: &str, k: &crate::value::Kind, strict: bool) -> Option<String> {
    let (whole, fraction) = n.split_once('.').unwrap_or((n, ""));
    let value = whole.parse::<u64>().ok()?;
    if matches!(k, crate::value::Kind::Date) && whole.len() <= 6 {
        let century = if value < 700_000 { 20_000_000 } else { 19_000_000 };
        return comparison_date(&(century + value).to_string(), k);
    }
    if strict && !matches!(k, crate::value::Kind::Date) && whole.len() <= 8 && value != 0 && fraction.bytes().any(|b| b != b'0') {
        return None;
    }
    if whole.len() == 7 {
        comparison_date(&format!("0{n}"), k)
    } else if (101..100_000).contains(&value) {
        comparison_date(&format!("{value:06}"), k)
    } else {
        comparison_date(n, k)
    }
}

/// A value as a date column's own text, to be compared with one: a DATE has
/// its midnight dropped, a DATETIME(fsp) gets a time and `fsp` digits (more
/// only where they say something). None = no date.
pub fn fit(v: &Value, fsp: Option<u8>) -> Option<String> {
    if matches!(v.to_text().as_deref(), Some("0" | "0000-00-00" | "0000-00-00 00:00:00")) {
        return Some(Dt { y: 0, m: 0, d: 0, t: 0, timed: fsp.is_some(), fsp: fsp.unwrap_or(0) as usize }.text());
    }
    let x = Dt::parse(v)?;
    x.days()?;
    let mut digits = 6;
    while digits > 0 && x.t % 10i64.pow(7 - digits as u32) == 0 {
        digits -= 1;
    }
    Some(match fsp {
        None if x.t == 0 => x.date(),
        None => Dt { timed: true, fsp: digits, ..x }.text(),
        Some(f) => Dt { timed: true, fsp: digits.max(f as usize), ..x }.text(),
    })
}

/// Microseconds to `fsp` digits of a second, half away from zero.
fn round_us(us: i64, fsp: u8) -> i64 {
    let unit = 10i64.pow(6 - u32::from(fsp.min(6)));
    (us.abs() + unit / 2) / unit * unit * us.signum()
}

/// The time `t` of the day `today`, as a DATE or DATETIME(fsp) column has it: -01:00:00
/// is 23:00 of the day before, 838:59:59 in a month from then.
pub(crate) fn time_on(today: &str, t: &str, fsp: Option<u8>) -> Option<String> {
    let day = Dt::parse_all(today.get(..10)?)?.0.days()?;
    let (us, ..) = time_all(&Value::Text(t.into()))?;
    let at = round_us(day * DAY + us + EPOCH * DAY, fsp.unwrap_or(0)) - EPOCH * DAY;
    Dt::at(at, fsp.is_some(), fsp.unwrap_or(0).into()).map(|d| d.text())
}

/// A text as a DATE (`fsp` None) or DATETIME(fsp) column stores it: fixed
/// width, so that text order is time order. All of it must be a date; what
/// the column cannot hold of a second rounds, as in MySQL, also into the
/// next day. A date with a zero part is taken (old dumps hold them).
pub fn store_date(s: &str, fsp: Option<u8>) -> Result<String, String> {
    // Nearly every value of a dump is already in that form.
    let b = s.as_bytes();
    let (width, digits) = fsp.map_or((10, 0), |f| (19 + if f > 0 { 1 + f as usize } else { 0 }, f as usize));
    let shape = |i: usize| match i { 4 | 7 => b'-', 10 => b' ', 13 | 16 => b':', 19 => b'.', _ => b'0' };
    if b.len() == width && b.iter().enumerate().all(|(i, c)| if shape(i) == b'0' { c.is_ascii_digit() } else { *c == shape(i) }) {
        let two = |i: usize| i64::from(b[i] - b'0') * 10 + i64::from(b[i + 1] - b'0');
        let (y, m, d) = (two(0) * 100 + two(2), two(5), two(8));
        if m <= 12 && (d <= 28 || m == 0 && d <= 31 || m > 0 && d <= month_len(y, m)) && (width == 10 || two(11) < 24 && two(14) < 60 && two(17) < 60) {
            return Ok(s.to_string());
        }
    }
    let bad = || format!("Incorrect {} value: '{}'", if fsp.is_some() { "datetime" } else { "date" }, s);
    let x = Dt::parse_all(s).filter(|x| x.1).ok_or_else(bad)?.0;
    let x = match x.days() {
        Some(day) => Dt::at(round_us(day * DAY + x.t + EPOCH * DAY, fsp.unwrap_or(0)) - EPOCH * DAY, fsp.is_some(), digits).ok_or_else(bad)?,
        // (A part of a date may be zero only as a dump writes it, above.)
        None if x.y + x.m + x.d == 0 => Dt { timed: fsp.is_some(), fsp: digits, ..x },
        None => return Err(bad()),
    };
    Ok(x.text())
}

/// The digits of a number before the point and the billionths after it. None:
/// it is below zero.
fn whole_and_part(v: &Value) -> Option<(i128, i64)> {
    let t = if let Value::Float(f) = v { format!("{:.9}", f) } else { v.to_text()? };
    let (whole, part) = t.split_once('.').unwrap_or((&t, ""));
    let part = format!("{:0<9.9}", part).parse().ok()?;
    let n = whole.parse::<i128>().ok()?;
    (n > 0 || n == 0 && !(whole.starts_with('-') && part > 0)).then_some((n, part))
}

/// A number as a DATE (`fsp` None) or DATETIME(fsp) column stores it, by
/// MySQL's rule: [YY]YYMMDD or [YY]YYMMDDhhmmss with zeros before it left out,
/// 0 is the zero date, and a day or month may be zero (what the sql_mode says
/// to that is looked at afterwards).
pub fn store_number(v: &Value, fsp: Option<u8>) -> Result<String, String> {
    let bad = || format!("Incorrect {} value: '{}'", if fsp.is_some() { "datetime" } else { "date" }, v.to_text().unwrap_or_default());
    let (n, part) = whole_and_part(v).ok_or_else(bad)?;
    let us = round_us((part + 500) / 1000, fsp.unwrap_or(0));
    let n = match n {
        // (Less than a second that does not round away is no zero date.)
        0 if us > 0 => return Err(bad()),
        0 | 10_000_101_000_000..=99_999_999_999_999 => n,
        101..=691_231 => (n + 20_000_000) * 1_000_000,
        700_101..=991_231 => (n + 19_000_000) * 1_000_000,
        10_000_101..=99_991_231 => n * 1_000_000,
        101_000_000..=691_231_235_959 => n + 20_000_000_000_000,
        700_101_000_000..=991_231_235_959 => n + 19_000_000_000_000,
        _ => return Err(bad()),
    };
    let at = |by: i128, of: i128| (n / by % of) as i64;
    let (y, m, d, h, i, s) = (at(10_000_000_000, 10_000), at(100_000_000, 100), at(1_000_000, 100), at(10_000, 100), at(100, 100), at(1, 100));
    if m > 12 || d > 31 || h > 23 || i > 59 || s > 59 || m > 0 && d > month_len(y, m) {
        return Err(bad());
    }
    let digits = fsp.unwrap_or(0).into();
    let x = Dt { y, m, d, t: (h * 3600 + i * 60 + s) * 1_000_000, timed: fsp.is_some(), fsp: digits };
    match x.micros() {
        Some(t) if us > 0 && fsp.is_some() => Dt::at(t + us, true, digits).map(|x| x.text()).ok_or_else(bad),
        _ => Ok(x.text()),
    }
}

/// What a text says that is compared with a date column (valid.rs).
/// None: it is no date and time from its start to its end.
pub(crate) struct Written {
    /// A day the calendar has.
    pub real: bool,
    /// 0000-00-00, and a month or day of zero.
    pub zero: bool,
    pub partial: bool,
    /// A time of day other than midnight.
    pub clock: bool,
    /// Between 1970 and 2038, as a TIMESTAMP holds it.
    pub stamp: bool,
}

pub(crate) fn written_moment(s: &str) -> Option<Written> {
    // (A time may end with its offset, +01:00.)
    let cut = s.len().checked_sub(6).and_then(|i| s.split_at_checked(i)).filter(|(_, off)| off.starts_with(['+', '-']) && minutes(off).is_some());
    let offset = cut.and_then(|(head, _)| Dt::parse_all(head)).filter(|x| x.1 && x.0.timed);
    let (x, _) = offset.or_else(|| Dt::parse_all(s)).filter(|x| x.1)?;
    let zero = x.y + x.m + x.d == 0;
    Some(Written { real: x.days().is_some(), zero, partial: !zero && (x.m == 0 || x.d == 0), clock: x.t != 0, stamp: in_stamp(&Dt { timed: true, fsp: 6, ..x }.text()) })
}

/// Is it a moment a TIMESTAMP can hold (UTC)?
pub(crate) fn in_stamp(t: &str) -> bool {
    fit(&Value::Text(t.into()), Some(6)).is_some_and(|t| ("1970-01-01 00:00:01".."2038-01-19 03:14:08").contains(&t.as_str()))
}

/// A value as a TIME(fsp) column stores it.
pub fn store_time(v: &Value, fsp: u8) -> Result<String, String> {
    let s = v.to_text().unwrap_or_default();
    if s.is_empty() {
        return Ok(time_text(0, fsp as usize));
    }
    if let Some(t) = clock_of_number(v, fsp) {
        return Ok(t);
    }
    match time_all(v) {
        Some((t, _, true)) if round_us(t, fsp).abs() <= MAX_TIME => Ok(time_text(round_us(t, fsp), fsp as usize)),
        _ => Err(format!("Incorrect time value: '{}'", s)),
    }
}

/// A number of more digits than a time has is a date and time: its clock.
fn clock_of_number(v: &Value, fsp: u8) -> Option<String> {
    if !matches!(v, Value::Int(_) | Value::UInt(_) | Value::Dec(..) | Value::Float(_)) || v.as_f64()? < 1e10 { return None; }
    store_number(v, Some(fsp)).ok()?.split_once(' ').map(|(_, t)| t.to_string())
}

/// What of a value a column cannot hold: in the way of a warning.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Lost {
    /// 1265, a note: a part that is not kept (the time in a DATE).
    Part,
    /// 1265: there is more than the value, or no value at all.
    Text,
    /// 1264.
    Range,
}

/// What INSERT IGNORE puts into a DATE (`fsp` None) or DATETIME column for a
/// value that `store_date` refuses.
pub(crate) fn nearest_date(v: &Value, fsp: Option<u8>) -> (String, Lost) {
    let s = v.to_text().unwrap_or_default();
    let written = matches!(v, Value::Text(_));
    if !written && whole_and_part(v).is_some_and(|(n, part)| n > 99_999_999_999_999 || n == 0 && part > 0) {
        return (zero_date(fsp), Lost::Range);
    }
    let Some((x, _)) = Dt::parse_all(&s) else {
        let low = if written { s.trim() == "0" || no_such_day(&s) } else { s.starts_with('-') || s.trim_matches(['0', '.']).is_empty() };
        return (zero_date(fsp), if low { Lost::Range } else { Lost::Text });
    };
    let kept = if fsp.is_some() { Dt { fsp: 6, ..x }.text() } else { x.date() };
    match store_date(&kept, fsp).ok().filter(|_| x.days().is_some()) {
        Some(d) => (d, Lost::Text),
        // (A day no month has, or a part that is zero.)
        None => (zero_date(fsp), if written && x.m <= 12 && x.d <= 31 { Lost::Range } else { Lost::Text }),
    }
}

/// Is it written as a date, of a day that its month does not have?
fn no_such_day(s: &str) -> bool {
    if s.split_whitespace().next().is_none_or(|d| d.chars().filter(|c| c.is_ascii_punctuation()).count() < 2) {
        return false;
    }
    let mut at = [0; 6];
    let mut parts = s.trim().split(|c: char| !c.is_ascii_digit());
    for (i, x) in at.iter_mut().enumerate() {
        match parts.next() {
            Some(p) if !p.is_empty() && p.len() <= if i == 0 { 4 } else { 2 } => *x = p.parse().unwrap_or(99),
            None if i > 2 => {}
            _ => return false,
        }
    }
    at[1] <= 12 && at[2] <= 31 && at[3] < 24 && at[4] < 60 && at[5] < 60
}

/// Has a value for a DATE column a time, which it loses?
pub(crate) fn has_time(v: &Value) -> bool {
    dropped_time(v).is_some()
}

/// The date and time that a DATE column takes the date of.
pub(crate) fn dropped_time(v: &Value) -> Option<String> {
    match v {
        Value::Text(s) if s.len() > 10 => Dt::parse(v).filter(|x| x.t != 0).map(|_| s.clone()),
        Value::Int(_) | Value::UInt(_) | Value::Dec(..) | Value::Float(_) => store_number(v, Some(0)).ok().filter(|t| !t.ends_with("00:00:00")),
        _ => None,
    }
}

/// The same for TIME; also what it loses of a value it takes.
pub(crate) fn nearest_time(v: &Value, fsp: u8) -> (String, Option<Lost>) {
    let text = |us: i64| time_text(us, fsp as usize);
    let s = v.to_text().unwrap_or_default();
    if s.is_empty() {
        return (text(0), None);
    }
    if let Some(t) = clock_of_number(v, fsp) {
        return (t, None);
    }
    let unsigned = s.trim().trim_start_matches('-');
    if let Some((t, _, all)) = time_all(v) {
        let us = round_us(t, fsp);
        if us.abs() > MAX_TIME {
            return (text(us.clamp(-MAX_TIME, MAX_TIME)), Some(Lost::Range));
        }
        let dated = unsigned.contains('-');
        return (text(us), if !all { Some(Lost::Text) } else if dated { Some(Lost::Part) } else { None });
    }
    if let Some(n) = v.as_i128().filter(|n| n.abs() > 8_385_959) {
        return (text(if n < 0 { -MAX_TIME } else { MAX_TIME }), Some(Lost::Range));
    }
    let a_time = unsigned.starts_with(|c: char| c.is_ascii_digit()) && !unsigned.contains('-');
    (text(0), Some(if a_time { Lost::Range } else { Lost::Text }))
}

/// Does the entire parameter give both a date and a time?
pub(crate) fn has_clock(s: &str) -> bool {
    Dt::parse_all(s).is_some_and(|(d, all)| all && d.timed)
}

/// CAST(v AS DATE / DATETIME(n) / TIME(n)): as stored, but what is no date
/// answers NULL and text after it is dropped.
pub fn cast_date(v: &Value, fsp: Option<u8>) -> Value {
    let Some(x) = Dt::parse(v) else { return Value::Null };
    // (A DATE drops the time, it does not round.)
    store_date(&if fsp.is_some() { Dt { fsp: 6, ..x }.text() } else { x.date() }, fsp).map_or(Value::Null, Value::Text)
}

pub fn cast_time(v: &Value, fsp: u8) -> Value {
    time_of(v).map_or(Value::Null, |(t, _)| Value::Text(time_text(round_us(t, fsp).clamp(-MAX_TIME, MAX_TIME), fsp as usize)))
}

/// Functions `query::as_dates` puts around TIME values, whose text is not in
/// the order of time ("-01:00:00", "100:00:00"): microseconds, back to text,
/// the number hhmmss, and today at that time.
pub const CLOCK_DIGITS: &str = "clock digits";
pub const TIME_US: &str = "as time";
pub const TIME_BACK: &str = "time text";
pub const GREATEST_DATE: &str = "greatest by date";
pub const STRICT_GREATEST_DATETIME: &str = "strict greatest datetime";
pub const STRICT_LEAST_DATETIME: &str = "strict least datetime";
pub const LEAST_DAY: &str = "least calendar day";
pub const GREATEST_DAY: &str = "greatest calendar day";
pub const TIME_NUM: &str = "time number";
/// The same where only an integer will do: rounded to a second first, as a
/// time is (10:11:59.6 is 101200, not 101160).
pub const TIME_WHOLE: &str = "time whole";
/// A DATE selected where the result also has a clock. No rounding
/// through a calendar day, as a stored date may have a zero part.
pub const MIDNIGHT: &str = "date at midnight";
pub const TIME_TODAY: &str = "time today";

/// The integer a date or time is: yyyymmdd, yyyymmddhhmmss or hhmmss. None:
/// it is none of them.
pub fn whole(t: &str) -> Option<i64> {
    let clock = |s: i64| s / 3600 * 10_000 + s / 60 % 60 * 100 + s % 60;
    if t.as_bytes().get(4) == Some(&b'-') {
        let mut x = Dt::parse_all(t)?.0;
        if x.t % 1_000_000 >= 500_000 {
            // (A date with a day of 0 has no next second.)
            x = x.days().and_then(|d| Dt::at(d * DAY + x.t + 500_000, true, 0)).unwrap_or(x);
        }
        let day = x.y * 10_000 + x.m * 100 + x.d;
        return Some(if x.timed { day * 1_000_000 + clock(x.t / 1_000_000) } else { day });
    }
    let (us, _) = time_of(&Value::Text(t.into()))?;
    Some(clock((us.abs() + 500_000) / 1_000_000) * us.signum())
}

/// Around a date made of a text ('2024-01-01' + INTERVAL 1.5 SECOND): six
/// digits after the second, or none if they are all 0, as in MySQL.
pub const SIX: &str = "six digits";

/// The zero date, before all others.
pub fn zero_date(fsp: Option<u8>) -> String {
    fit(&Value::Int(0), fsp).unwrap_or_default()
}

/// Around a text or number that TIMEDIFF takes from a DATE: it as a date.
pub const A_DAY: &str = "as a day";
/// Around a DATE column that ADDTIME adds, until `ADDTIME` has its fourth
/// argument: its days are added.
pub const DAYS_ADDED: &str = "as days added";

/// A date alone as the days since 1970, also with a month or day of 0 (as
/// MySQL counts them: 2001-00-00 is 2000-11-30). None: no date, or with a time.
fn a_day(v: &Value) -> Option<i64> {
    let (x, _) = match v {
        // (With a fraction it has a time.)
        Value::Text(_) | Value::Bytes(_) => Dt::parse_all(&v.to_text()?).filter(|(_, all)| *all || !v.to_text().is_some_and(|t| t.contains('.')))?,
        v => Dt::parse_all(&format!("{:06}", v.as_f64().filter(|n| *n >= 101.0)? as i64))?,
    };
    (!x.timed && (x.y, x.m, x.d) != (0, 0, 0)).then(|| days_of(x.y, x.m.max(1), x.d.max(1)) - i64::from(x.m == 0) * 31 - i64::from(x.d == 0))
}

/// The function `query::as_dates` puts around what is compared with a date.
pub const FIT: &str = "as date";
/// The third argument of FIT distinguishes a text bound from a stored date.
pub const RANGE_TEXT: &str = "text in a range";
/// A day literal converted to the precision of a TIME column.
pub(crate) fn clock_of_day(s: &str, fsp: u8) -> Option<String> {
    let t = Dt::parse_all(s)?.0.t;
    Some(time_text(round_us(t, fsp), fsp.into()))
}

/// A decimal supplies its own scale, an approximate number six places.
pub(crate) fn fractional_moment(num: &str) -> Option<String> {
    let n = num.parse::<f64>().ok()?;
    if !(0.0 < n && n < 1.0) { return None; }
    let fsp = if num.contains(['E', 'e']) { 6 } else { num.split_once('.')?.1.len().min(6) };
    Some(Dt { y: 0, m: 0, d: 0, t: (n * 1_000_000.0).round() as i64, timed: true, fsp }.text())
}

pub const STRICT_CLOCK: &str = "strict time in list";
pub const LIST_BRANCH: &str = "day list branch";
pub const RANGE_MOMENT: &str = "range moment";
/// A temporal parameter can supply a comparison key even for a day
/// such as February 31. It cannot be stored or used in date arithmetic.
pub(crate) const RANGE_PARAMETER: &str = "nadb range parameter";
pub(crate) fn range_parameter(s: &str) -> Option<String> {
    let (d, all) = Dt::parse_parts(s, false)?;
    (all && (d.m == 0 || d.d == 0 || d.d > month_len(d.y, d.m)))
        .then(|| Dt { timed: true, fsp: 6, ..d }.text())
}

/// Take the day alone (no date gives the zero date or NULL).
pub const DAY_ONLY: &str = "day";
pub const CHOICE_READ: &str = "conditional read";
pub const CHOICE_WRITE: &str = "conditional write";
pub const STRICT_DAY: &str = "strict day";
pub const DAY_OR_NULL: &str = "day or null";
pub const STRICT: &str = "strict";

/// A partial date can be compared in an IN list even when the
/// connection would reject it as a new stored value.
pub(crate) fn partial_day(s: &str, fsp: Option<u8>) -> Option<String> {
    let (x, complete) = Dt::parse_all(s)?;
    if !complete || x.m != 0 && x.d != 0 || x.y == 0 && x.m == 0 && x.d == 0 {
        return None;
    }
    Some(if fsp.is_none() && x.t == 0 { x.date() } else {
        Dt { timed: true, fsp: x.fsp.max(fsp.unwrap_or(0) as usize), ..x }.text()
    })
}

/// A numeric constant converted by a DATE column compares as
/// YYYYMMDD. DATETIME and TIMESTAMP instead use packed values.
pub(crate) fn numeric_bound(n: &str, kind: &crate::value::Kind, stamp: bool) -> Option<i64> {
    use crate::value::Kind;
    let v = crate::value::parse_number(n)?;
    if stamp {
        let d = Dt::parse(&v)?;
        d.days()?;
        return Some(pack(d));
    }
    let (mut d, all) = Dt::parse_parts(&v.to_text()?, false)?;
    if !all || (d.m == 0 || d.d == 0) && crate::rare::zeros() & crate::session::ZERO_IN_DATE == 0 {
        return None;
    }
    if matches!(kind, Kind::Date) {
        if d.t >= DAY - 500_000 { d = Dt::at((d.days()? + 1) * DAY, false, 0)?; }
        return Some(d.y * 10000 + d.m * 100 + d.d);
    }
    Some(pack(d))
}

pub const PACKED_MOMENT: &str = "packed moment";
pub const RANGE_DOUBLE: &str = "nadb range double";
fn pack(d: Dt) -> i64 {
    let day = (d.y * 13 + d.m) << 5 | d.d;
    let sec = d.t / 1_000_000;
    let clock = ((sec / 3600) << 12) | ((sec / 60 % 60) << 6) | (sec % 60);
    ((day << 17 | clock) << 24) | (d.t % 1_000_000)
}

/// Has a number the shape of a date (MySQL takes 20260231 here, not 5)?
pub fn like_a_date(n: &str) -> bool {
    let Ok(n) = n.parse::<u64>() else { return false };
    let days = if n > 99_999_999 { n / 1_000_000 } else { n };
    n == 0 || n > 100 && days <= 99_991_231 && days / 100 % 100 <= 12 && days % 100 <= 31
}

/// The type of a typed literal (DATE '2026-01-02'), which must be one.
pub fn literal_type(word: &str, t: &str) -> Result<String, String> {
    let digits = t.rsplit_once('.').map_or(0, |(_, f)| f.trim_end().len().min(6));
    let day = || store_date(t, Some(6)).ok().filter(|d| !d.contains("-00"));
    Ok(match word {
        "DATE" if day().is_some_and(|d| d.ends_with(" 00:00:00.000000")) && !t.contains(':') => "date".into(),
        "TIMESTAMP" if day().is_some() && t.contains(':') => format!("datetime({})", digits),
        "TIME" if store_time(&Value::Text(t.into()), 6).is_ok() => format!("time({})", digits),
        _ => return Err(format!("Incorrect {} value: '{}'", if word == "TIMESTAMP" { "DATETIME" } else { word }, t)),
    })
}

/// A date or time function, None if `name` is none. `now` is the
/// statement's time.
pub fn func(name: &str, a: &[Value], now: &str, rare: &crate::rare::Rare) -> Option<Result<Value, String>> {
    let null = Value::Null;
    let arg = |i: usize| a.get(i).unwrap_or(&null);
    let text = |i: usize| arg(i).to_text();
    let int = |v: Option<i64>| v.map_or(Value::Null, Value::Int);
    let txt = |v: Option<String>| v.map_or(Value::Null, Value::Text);
    let dt = || Dt::parse(arg(0));
    let tm = || time_of(arg(0)).map(|t| t.0.abs() / 1_000_000);
    let part = |unit: &str, v: &Value| -> Option<i64> {
        let t = || time_of(v).map(|t| t.0.abs());
        let d = || Dt::parse(v);
        match unit {
            "year" => Some(d()?.y),
            "quarter" => Some((d()?.m + 2) / 3),
            "month" => Some(d()?.m),
            "week" => week(&d()?, 0, false).map(|w| w.0),
            "day" => Some(d()?.d),
            "hour" => Some(t()? / 3_600_000_000),
            "minute" => Some(t()? / 60_000_000 % 60),
            "second" => Some(t()? / 1_000_000 % 60),
            "microsecond" => Some(t()? % 1_000_000),
            _ => None,
        }
    };
    match name {
        // (With a second argument: query::time_only.)
        TIME_US if a.len() > 1 => {
            let dated = text(0).is_some_and(|t| t.contains('-') && Dt::parse_all(&t).is_some());
            let t = time_all(arg(0)).filter(|t| t.2 && !dated);
            if t.is_none() && !arg(0).is_null() && (text(1).as_deref() == Some(STRICT_CLOCK) || !dated && text(1).as_deref() == Some(STRICT)) {
                return Some(Err(format!("Truncated incorrect time value: '{}'", text(0).unwrap_or_default())));
            }
            return Some(Ok(if arg(0).is_null() { Value::Null } else { Value::Int(t.map_or(i64::MIN, |t| t.0)) }));
        }
        TIME_US => return Some(Ok(int(time_of(arg(0)).map(|t| t.0)))),
        // A mixed numeric IN compares HHMMSS. Keep the sentinel for
        // a non-clock distinct from a SQL NULL and from midnight.
        CLOCK_DIGITS => {
            let Value::Int(us) = arg(0) else { return Some(Ok(Value::Null)) };
            let us = i128::from(*us);
            if us == i128::from(i64::MIN) { return Some(Ok(Value::Int(i64::MIN))); }
            let s = us.abs() / 1_000_000;
            let hms = (s / 3600 * 10_000 + s / 60 % 60 * 100 + s % 60) * us.signum();
            return Some(Ok(Value::Dec(hms * 1_000_000 + us % 1_000_000, 6)));
        }
        TIME_BACK => return Some(Ok(txt(arg(0).as_i128().map(|t| time_text(t as i64, arg(1).as_i128().unwrap_or(0) as usize))))),
        PACKED_MOMENT => return Some(Ok(int(Dt::parse(arg(0)).map(pack)))),
        TIME_NUM => {
            // The fraction with the type's digits when given (else six).
            let digits = arg(1).as_i128().map(|d| d.clamp(0, 6) as u32);
            let frac = |whole: i128, us: i128| -> Value {
                match digits {
                    Some(0) => Value::Int(whole as i64),
                    Some(d) => Value::Dec(whole * 10i128.pow(d) + us / 10i128.pow(6 - d), d as u8),
                    None => Value::Dec(whole * 1_000_000 + us, 6),
                }
            };
            // (Of a date: yyyymmdd, or yyyymmddhhmmss.)
            if let Some(x) = arg(0).to_text().filter(|t| t.as_bytes().get(4) == Some(&b'-')).and_then(|t| Dt::parse_all(&t)).map(|x| x.0) {
                let day = i128::from(x.y * 10_000 + x.m * 100 + x.d);
                let s = x.t / 1_000_000;
                let n = day * 1_000_000 + i128::from(s / 3600 * 10_000 + s / 60 % 60 * 100 + s % 60);
                return Some(Ok(match (x.timed, x.fsp) {
                    (false, _) => Value::Int(day as i64),
                    (_, 0) => Value::Int(n as i64),
                    _ => frac(n, i128::from(x.t % 1_000_000)),
                }));
            }
            return Some(Ok(time_of(arg(0)).map_or(Value::Null, |(t, fsp)| {
                let s = t.abs() / 1_000_000;
                let n = (s / 3600 * 10_000 + s / 60 % 60 * 100 + s % 60) * t.signum();
                if fsp == 0 { Value::Int(n) } else { frac(i128::from(n), i128::from(t % 1_000_000)) }
            })))
        }
        SIX => {
            let t = text(0).map(|t| match t.split_once('.') {
                Some((s, f)) if f.bytes().all(|c| c == b'0') => s.into(),
                Some((s, f)) => format!("{}.{:0<6}", s, f),
                None => t,
            });
            return Some(Ok(txt(t)));
        }
        TIME_WHOLE => return Some(Ok(int(text(0).and_then(|t| whole(&t))))),
        MIDNIGHT => {
            let fsp = arg(1).as_i128().unwrap_or(0).clamp(0, 6) as usize;
            return Some(Ok(txt(Dt::parse(arg(0)).map(|d| Dt { timed: true, fsp, t: 0, ..d }.text()))));
        }
        TIME_TODAY => {
            let day = Dt::parse(&Value::Text(now.to_string())).and_then(|d| d.days());
            return Some(Ok(txt(time_of(arg(0)).and_then(|(t, fsp)| Dt::at(day? * DAY + t, true, fsp)).map(|d| d.text()))));
        }
        _ => {}
    }
    if name == A_DAY {
        return Some(Ok(txt(a_day(arg(0)).and_then(|d| Dt::at(d * DAY, true, 0)).map(|d| d.text()))));
    }
    if name == FIT {
        // (What is no date compares as the zero date.)
        let fsp = arg(1).as_i128().map(|f| f as u8);
        let how = if let Value::Text(t) = arg(2) { t.as_str() } else { "" };
        let zero = !arg(0).is_null() && (!arg(2).is_null() && how != DAY_OR_NULL || !matches!(arg(0), Value::Text(_)));
        let mut d = if how == RANGE_MOMENT && text(0).as_deref() == Some("00:00:00") {
            Some(zero_date(fsp))
        } else { fit(arg(0), fsp) };
        if how == CHOICE_READ {
            if d.is_none() && crate::rare::zeros() & crate::session::ZERO_IN_DATE != 0 {
                d = partial_day(&text(0).unwrap_or_default(), fsp);
            }
            if fsp.is_none() { if let Some(t) = &mut d { t.truncate(10); } }
            return Some(Ok(txt(d)));
        }
        if how == CHOICE_WRITE {
            if a.len() == 4 && arg(3).is_null() { return Some(Ok(arg(0).clone())); }
            let s = text(0).unwrap_or_default();
            if d.is_none() && crate::rare::zeros() & crate::session::ZERO_IN_DATE != 0 {
                d = partial_day(&s, fsp);
            }
            if crate::query::STRICT_WRITE.get() && !arg(0).is_null() && (d.is_none() || s == "0") {
                return Some(Err(format!("Incorrect {} value: '{}'", if fsp.is_some() { "DATETIME" } else { "DATE" }, s)));
            }
        }
        if how == LIST_BRANCH {
            let v = arg(0);
            let s = text(0).unwrap_or_default();
            if matches!(v, Value::Text(_) | Value::Bytes(_)) {
                if s == "0" { d = None; }
                if s == "0000-00-00 00:00:00.000000" { d = Some(s.clone()); }
                if d.is_none() { d = partial_day(&s, fsp); }
            } else if d.is_none() {
                // Short positive numbers are partial days, not failed
                // string reads. Keep them distinct from the zero date.
                if let Some(n) = v.as_i128().filter(|n| (0..=31).contains(n) && !s.starts_with('-')) {
                    d = Some(format!("2000-00-{n:02} 00:00:00.000000"));
                }
            }
            if crate::query::STRICT_WRITE.get() && !v.is_null() && d.is_none() {
                return Some(Err(format!("Truncated incorrect datetime value: '{}'", crate::warn::shown(&s))));
            }
            if arg(3).as_i128() == Some(1) {
                if let Some(t) = &mut d {
                    t.truncate(10);
                    t.push_str(" 00:00:00.000000");
                }
            }
            return Some(Ok(txt(d)));
        }
        // A fractional DATETIME extremum may have a zero date
        // with a nonzero time. Retain its microseconds.
        if d.is_none() && fsp.is_some() && text(0).is_some_and(|t| t.starts_with("0000-00-00 00:00:00.")) {
            d = Dt::parse(arg(0)).map(|x| Dt { timed: true, fsp: x.fsp.max(fsp.unwrap_or(0) as usize), ..x }.text());
        }
        if d.is_none() && (how == RANGE_MOMENT || how == RANGE_TEXT && crate::rare::zeros() & crate::session::ZERO_IN_DATE != 0) {
            // A partial day already present in a column retains its place
            // in the range, even under a stricter connection mode.
            d = Dt::parse(arg(0)).filter(|x| (x.m == 0 || x.d == 0) && x.m <= 12 && x.d <= 31)
                .map(|x| Dt { timed: true, fsp: 6, ..x }.text());
        }
        // FIT also accepts a zero already stored in a temporal column.
        // A text or binary bound must pass the session's date checks.
        if how == RANGE_TEXT && crate::query::STRICT_WRITE.get() && !arg(0).is_null()
            && (d.is_none() || text(0).as_deref() == Some("0") || !crate::rare::zero_dates() && d.as_deref().is_some_and(|s| s.starts_with("0000-00-00"))) {
            return Some(Err(format!("Incorrect DATETIME value: '{}'", text(0).unwrap_or_default())));
        }
        if let (true, None, Value::Text(t)) = (how == STRICT || how == STRICT_DAY, &d, arg(0)) {
            return Some(Err(format!("Incorrect {} value: '{}'", if fsp.is_some() { "DATETIME" } else { "DATE" }, t)));
        }
        if let (true, Some(d)) = (how == DAY_ONLY || how == STRICT_DAY || how == DAY_OR_NULL, &mut d) {
            d.truncate(10);
        }
        return Some(Ok(d.or_else(|| zero.then(|| zero_date(fsp))).map_or(Value::Null, Value::Text)));
    }
    let n_args = match name {
        "date" | "time" | "year" | "month" | "day" | "dayofmonth" | "hour" | "minute" | "second" | "microsecond" | "quarter" | "dayofweek" | "weekday" | "dayofyear" | "weekofyear" | "dayname" | "monthname" | "last_day" | "to_days" | "from_days"
        | "time_to_sec" | "sec_to_time" | "to_seconds" => 1..=1,
        "week" | "yearweek" | "from_unixtime" => 1..=2,
        "timestamp" => 1..=3,
        "unix_timestamp" | UNIX_OF_UTC | "curtime" | "current_time" | "utc_time" => 0..=1,
        "datediff" | "date_format" | "str_to_date" | "makedate" | "extract" | "time_format" => 2..=2,
        // (The third: the digits of the answer, query::typed.)
        "timediff" | "addtime" | "subtime" => 2..=4,
        "timestampdiff" | "timestampadd" | "convert_tz" | "maketime" => 3..=3,
        "date_add" | "date_sub" | "adddate" | "subdate" => 2..=3,
        _ => return None,
    };
    if !n_args.contains(&a.len()) {
        return Some(Err(format!("Incorrect parameter count in the call to native function '{}'", name.to_uppercase())));
    }
    let r = match name {
        // (0000-00-00 and 2024-02-00 are dates unless sql_mode says no; a
        // column's always: query::dates_in.)
        "date" => txt(dt().filter(|x| x.days().is_some() || crate::rare::zero_dates()).map(|x| x.date())),
        "time" => txt(time_of(arg(0)).map(|(t, f)| time_text(t, f))),
        "year" | "month" | "day" | "quarter" | "hour" | "minute" | "second" | "microsecond" => int(part(name, arg(0))),
        "dayofmonth" => int(part("day", arg(0))),
        "dayofweek" => int(dt().and_then(|x| Some((x.weekday()? + 1) % 7 + 1))),
        "weekday" => int(dt().and_then(|x| x.weekday())),
        "dayofyear" => int(dt().and_then(|x| x.day_of_year())),
        "dayname" => txt(dt().and_then(|x| Some(crate::rare::words(rare.locale)[25 + x.weekday()? as usize].to_string()))),
        "monthname" => txt(dt().and_then(|x| Some(crate::rare::words(rare.locale)[usize::try_from(x.m).ok().filter(|m| (1..=12).contains(m))?].to_string()))),
        "week" if a.len() == 1 => int(dt().and_then(|x| week(&x, rare.week.into(), false)).map(|w| w.0)),
        "week" => int(dt().and_then(|x| week(&x, arg(1).as_i128().unwrap_or(0) as i64, false)).map(|w| w.0)),
        "weekofyear" => int(dt().and_then(|x| week(&x, 3, false)).map(|w| w.0)),
        "yearweek" => int(dt().and_then(|x| week(&x, arg(1).as_i128().unwrap_or(0) as i64, true)).map(|(w, y)| y * 100 + w)),
        "last_day" => txt(dt().and_then(|x| (x.m > 0 && x.d > 0).then(|| Dt { d: month_len(x.y, x.m), ..x }.date()))),
        "to_seconds" => int(dt().and_then(|x| Some(day_number(&x)? * 86_400 + x.t / 1_000_000))),
        "time_format" => txt(time_of(arg(0)).zip(text(1)).filter(|(_, f)| !f.is_empty()).and_then(|((t, _), f)| time_format(t, &f))),
        "to_days" => int(dt().and_then(|x| day_number(&x))),
        "from_days" if arg(0).as_f64().is_some_and(|n| n.round() <= 365.0 || n.round() >= 3_652_500.0) => Value::Text("0000-00-00".into()),
        "from_days" => txt(arg(0).as_f64().and_then(|n| Dt::at((n.round() as i64 - EPOCH).checked_mul(DAY)?, false, 0)).map(|x| x.date())),
        "makedate" => txt((|| {
            let (y, n) = (arg(0).as_f64()?.round() as i64, arg(1).as_f64()?.round() as i64);
            let y = if y < 0 { return None } else if y < 70 { 2000 + y } else if y < 100 { 1900 + y } else { y };
            (n > 0 && (0..=9999).contains(&y)).then(|| Dt::at(days_of(y, 1, 1).checked_add(n - 1)?.checked_mul(DAY)?, false, 0))?.map(|x| x.date())
        })()),
        "maketime" => txt((|| {
            let (h, m) = (arg(0).as_f64()?.round() as i64, arg(1).as_f64()?.round() as i64);
            let (s, f) = time_of(&Value::Text(format!("0:0:{}", text(2)?)))?;
            ((0..60).contains(&m) && (0.0..60.0).contains(&arg(2).as_f64()?)).then(|| time_text(((h.abs().min(900) * 60 + m) * 60_000_000 + s).min(MAX_TIME) * if h < 0 { -1 } else { 1 }, f))
        })()),
        "datediff" => int(dt().and_then(|x| Some(x.days()? - Dt::parse(arg(1))?.days()?))),
        "timediff" | "addtime" | "subtime" => {
            let (Some(x), Some(y)) = (text(0), text(1)) else { return Some(Ok(Value::Null)) };
            // (With a time: a date alone is read as a time, 2026 is 20 min 26 s.
            // A DATE comes as a DATETIME: moments::times_added.)
            let dated = |s: &str| s.len() > 10 && s.as_bytes()[4] == b'-';
            // (NULL: as the values have them. None: a text plus a time has
            // six, or none.)
            let given = |v: &Value| if v.to_text().is_some_and(|t| dated(&t)) { Dt::parse(v).map_or(0, |x| x.fsp) } else { time_of(v).map_or(0, |x| x.1) };
            // (An empty text: not said.)
            let digits = |us: i64| match a.get(2).filter(|d| !matches!(d, Value::Text(_))) {
                None => if us % 1_000_000 == 0 { 0 } else { 6 },
                Some(d) => d.as_i128().map_or_else(|| given(arg(0)).max(given(arg(1))), |d| d as usize),
            };
            if name == "timediff" {
                if dated(&x) != dated(&y) {
                    return Some(Ok(Value::Null));
                }
                let of = |v: &Value| if dated(&x) { Dt::parse(v).and_then(|x| x.micros()) } else { time_of(v).map(|x| x.0) };
                txt(of(arg(0)).zip(of(arg(1))).map(|(p, q)| time_text((p - q).clamp(-MAX_TIME, MAX_TIME), digits(p - q))))
            } else {
                let t = match Some(&y).filter(|_| a.len() == 4) {
                    // (To a date and time all its days are added, since year 0.)
                    Some(_) if dated(&x) && name == "subtime" => None,
                    Some(d) => Dt::parse_all(d).and_then(|(d, _)| Some(if dated(&x) { d.days()? + 719_528 } else { d.d } * DAY)),
                    None => time_of(arg(1)).filter(|_| !dated(&y)).map(|t| t.0),
                };
                let Some(t) = t else { return Some(Ok(Value::Null)) };
                let t = if name == "subtime" { -t } else { t };
                if dated(&x) {
                    txt(dt().and_then(|d| Dt::at(d.micros()? + t, true, 0)).map(|d| Dt { fsp: digits(d.t), ..d }.text()))
                } else {
                    txt(time_of(arg(0)).map(|(p, _)| (p + t).clamp(-MAX_TIME, MAX_TIME)).map(|t| time_text(t, digits(t))))
                }
            }
        }
        "time_to_sec" => {
            let neg = time_of(arg(0)).is_some_and(|t| t.0 < 0);
            int(tm().map(|t| if neg { -t } else { t }))
        }
        "sec_to_time" => txt(text(0).and_then(|s| {
            let (neg, b) = s.strip_prefix('-').map_or((false, &s[..]), |b| (true, b));
            // (The number a text begins with.)
            let b = &b[..b.bytes().enumerate().take_while(|&(i, c)| c.is_ascii_digit() || c == b'.' && !b[..i].contains('.')).count()];
            let (w, f) = b.split_once('.').unwrap_or((b, ""));
            let (us, n, _) = fraction(f.as_bytes());
            let n = if matches!(arg(0), Value::Text(_)) { 6 } else { n };
            let t = (w.parse::<i64>().unwrap_or(if w.len() > 18 && w.bytes().all(|b| b.is_ascii_digit()) { 4_000_000 } else { 0 }).min(4_000_000) * 1_000_000 + us).min(MAX_TIME);
            Some(time_text(if neg { -t } else { t }, n))
        })),
        "curtime" | "current_time" | "utc_time" => {
            let utc = (name == "utc_time").then(|| crate::zone::utc_now(now));
            let now = utc.as_deref().unwrap_or(now);
            let f = arg(0).as_i128().unwrap_or(0).clamp(0, 6) as usize;
            txt(now.get(11..if f == 0 { 19 } else { 20 + f }).map(String::from))
        }
        "timestamp" => match a.len() {
            1 => txt(dt().filter(|x| x.days().is_some() || crate::rare::zero_dates()).map(|x| Dt { timed: true, ..x }.text())),
            // (Not a time: one with a date.)
            _ if text(1).is_some_and(|t| t.len() > 10 && t.as_bytes()[4] == b'-') => Value::Null,
            _ => txt(dt().zip(time_of(arg(1))).and_then(|(x, (t, f))| Dt::at(x.micros()? + t, true, arg(2).as_i128().map_or(x.fsp.max(f), |d| d as usize))).map(|x| x.text())),
        },
        "unix_timestamp" | UNIX_OF_UTC => {
            let x = if a.is_empty() { Dt::parse(&Value::Text(crate::zone::utc_now(&now[..19]))) } else { dt() };
            match x.map(|x| (x.micros().map_or(0, |us| if name == UNIX_OF_UTC || a.is_empty() { us } else { to_utc(us) }), x.fsp)) {
                None if a.first().is_some_and(|v| v.is_null()) => Value::Null,
                None => Value::Int(0),
                // Outside what a timestamp holds: 0.
                Some((us, _)) if !(0..32_536_771_200_000_000).contains(&us) => Value::Int(0),
                Some((us, 0)) => Value::Int(us / 1_000_000),
                Some((us, f)) => Value::Dec(us as i128 / 10i128.pow(6 - f as u32), f as u8),
            }
        }
        "from_unixtime" => {
            let secs = match arg(0) {
                Value::Null => return Some(Ok(Value::Null)),
                Value::Dec(d, s) if *s <= 6 => Some((d.saturating_mul(10i128.pow(6 - *s as u32)), *s as usize)),
                Value::Int(i) => Some((*i as i128 * 1_000_000, 0)),
                v => v.as_f64().map(|f| ((f * 1e6).round() as i128, 6)),
            };
            let x = secs.filter(|(us, _)| (0..32_536_771_200_000_000).contains(us)).and_then(|(us, f)| Dt::at(to_local(us as i64), true, f));
            match (x, a.len()) {
                (x, 1) => txt(x.map(|x| x.text())),
                (x, _) => txt(x.zip(text(1)).and_then(|(x, f)| format(&x, &f, rare.locale))),
            }
        }
        "date_format" => txt(dt().zip(text(1)).and_then(|(x, f)| if f.is_empty() { None } else { format(&x, &f, rare.locale) })),
        "str_to_date" => match (text(0), text(1)) {
            (Some(s), Some(f)) => match str_to_date(&s, &f) {
                Ok(r) => txt(r),
                Err(e) => return Some(Err(e)),
            },
            _ => Value::Null,
        },
        "convert_tz" => {
            let named = |i: usize| text(i).map_or(Ok(None), |t| zone(&t));
            let (from, to) = match (named(1), named(2)) {
                (Ok(f), Ok(t)) => (f, t),
                (Err(e), _) | (_, Err(e)) => return Some(Err(e)),
            };
            txt((|| {
            let (from, to) = (from?, to?);
            let x = Dt { timed: true, ..dt()? };
            let utc = crate::tz::utc_us(x.micros()?, from);
            // Outside what a timestamp holds (the second 0 is), it is left as
            // it is.
            if !(1_000_000..32_536_771_200_000_000).contains(&utc) {
                return Some(x.text());
            }
            Some(Dt::at(crate::tz::local_us(utc, to), true, x.fsp)?.text())
            })())
        }
        "extract" => {
            let unit = text(0).unwrap_or_default();
            // Two or more: DAY_MINUTE of the 2nd, 01:02 is 20102.
            const NAMES: [&str; 5] = ["day", "hour", "minute", "second", "microsecond"];
            let at = |n: &str| NAMES.iter().position(|x| *x == n);
            if let Some((from, to)) = unit.split_once('_').and_then(|(a, b)| Some((at(a)?, at(b)?))).filter(|(a, b)| a < b) {
                let Some((t, _)) = time_of(arg(1)) else { return Some(Ok(Value::Null)) };
                let text = arg(1).to_text().unwrap_or_default();
                let dated = text.contains(' ') && text.trim_start().get(..5).is_some_and(|h| h[..4].bytes().all(|c| c.is_ascii_digit()) && h.as_bytes()[4].is_ascii_punctuation()) || text.len() >= 12 && text.bytes().all(|c| c.is_ascii_digit());
                let day = if from > 0 || !dated { 0 } else { Dt::parse(arg(1)).map_or(0, |x| x.d) };
                let us = t.abs();
                let all = [day, us / 3_600_000_000, us / 60_000_000 % 60, us / 1_000_000 % 60, us % 1_000_000];
                let v = (from..=to).fold(0, |v, i| v * if i == 4 { 1_000_000 } else { 100 } + all[i]);
                return Some(Ok(Value::Int(if t < 0 { -v } else { v })));
            }
            if !matches!(unit.as_str(), "year" | "quarter" | "month" | "week" | "day" | "hour" | "minute" | "second" | "microsecond" | "year_month") {
                return Some(Err(format!("EXTRACT({}) is not supported yet", unit.to_uppercase())));
            }
            let sign = if whole_days(&unit) || time_of(arg(1)).is_none_or(|t| t.0 >= 0) { 1 } else { -1 };
            int(if unit == "year_month" { Dt::parse(arg(1)).map(|x| x.y * 100 + x.m) } else { part(&unit, arg(1)) }.map(|v| v * sign))
        }
        "timestampdiff" => {
            let unit = text(0).unwrap_or_default();
            let (Some(x), Some(y)) = (Dt::parse(arg(1)), Dt::parse(arg(2))) else { return Some(Ok(Value::Null)) };
            let (Some(p), Some(q)) = (x.micros(), y.micros()) else { return Some(Ok(Value::Null)) };
            let months = || {
                let (lo, hi, sign) = if p <= q { (x, y, 1) } else { (y, x, -1) };
                let n = (hi.y * 12 + hi.m) - (lo.y * 12 + lo.m) - i64::from((hi.d, hi.t) < (lo.d, lo.t));
                sign * n
            };
            Value::Int(match unit.as_str() {
                "microsecond" => q - p,
                "second" => (q - p) / 1_000_000,
                "minute" => (q - p) / 60_000_000,
                "hour" => (q - p) / 3_600_000_000,
                "day" => (q - p) / DAY,
                "week" => (q - p) / (7 * DAY),
                "month" => months(),
                "quarter" => months() / 3,
                "year" => months() / 12,
                u => return Some(Err(format!("unknown unit {} in TIMESTAMPDIFF", u))),
            })
        }
        "date_add" | "date_sub" | "adddate" | "subdate" | "timestampadd" => {
            let day = Value::Text("day".into()); // ADDDATE(d, n)
            let (x, n, unit) = match (name, a.len()) {
                ("timestampadd", _) => (arg(2), arg(1), arg(0)),
                ("adddate" | "subdate", 2) => (arg(0), arg(1), &day),
                (_, 3) => (arg(0), arg(1), arg(2)),
                _ => return Some(Err(format!("{} needs an INTERVAL", name.to_uppercase()))),
            };
            let unit = unit.to_text().unwrap_or_default();
            let sign = if name.contains("sub") { -1 } else { 1 };
            match interval(n, &unit) {
                Err(e) => return Some(Err(e)),
                Ok(None) => Value::Null,
                Ok(Some(iv)) => txt(Dt::parse(x).and_then(|x| add(x, iv, !whole_days(&unit), sign)).map(|x| x.text())),
            }
        }
        _ => return None,
    };
    Some(Ok(r))
}
