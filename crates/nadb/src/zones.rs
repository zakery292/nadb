//! `nadb zones [--from DIR]`: the named time zones of this machine
//! (/usr/share/zoneinfo) into the tables `mysql.time_zone*`, through the log
//! like any other rows. All nodes convert from these tables only.

use crate::cluster::Member;
use crate::{die, field, SqlConn};
use std::collections::BTreeMap;
use std::path::Path;

/// (seconds east of UTC, daylight saving, abbreviation)
type Kind = (i32, bool, String);

/// The rules of a file.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Zone {
    kinds: Vec<Kind>,
    /// (from this second on, which kind)
    changes: Vec<(i64, usize)>,
}

/// MySQL's tables hold what 32 bits hold: until January 2038.
const LAST_YEAR: i64 = 2037;

/// Read a compiled zone file (RFC 8536); None: it is not one.
fn read(b: &[u8]) -> Option<Zone> {
    // (Version 2 has all again, with times of 64 bits, and a rule for the
    // years after the last change.)
    let head = |b: &[u8]| -> Option<[usize; 6]> {
        let n = |i: usize| Some(u32::from_be_bytes(b.get(20 + 4 * i..24 + 4 * i)?.try_into().ok()?) as usize);
        (b.get(..4)? == b"TZif").then_some([n(0)?, n(1)?, n(2)?, n(3)?, n(4)?, n(5)?])
    };
    let size = |[utc, std, leap, time, kind, chars]: [usize; 6], w: usize| time * (w + 1) + kind * 6 + chars + leap * (w + 4) + std + utc;
    let (mut n, mut w, mut at) = (head(b)?, 4, 44);
    if b[4] >= b'2' {
        let next = at + size(n, 4);
        (n, w, at) = (head(b.get(next..)?)?, 8, next + 44);
    }
    let [_, _, _, times, kinds, chars] = n;
    let data = b.get(at..at + size(n, w))?;
    let (when, rest) = data.split_at(times * w);
    let (which, rest) = rest.split_at(times);
    let (ks, rest) = rest.split_at(kinds * 6);
    let names = &rest[..chars];
    let mut z = Zone { kinds: Vec::new(), changes: Vec::new() };
    for k in ks.chunks(6) {
        let name = names.get(k[5] as usize..)?.split(|c| *c == 0).next()?;
        z.kinds.push((i32::from_be_bytes(k[..4].try_into().ok()?), k[4] != 0, String::from_utf8_lossy(name).into_owned()));
    }
    for (t, k) in when.chunks(w).zip(which) {
        let t = if w == 8 { i64::from_be_bytes(t.try_into().ok()?) } else { i64::from(i32::from_be_bytes(t.try_into().ok()?)) };
        let k = usize::from(*k);
        z.kinds.get(k)?;
        if t > i64::from(i32::MAX) {
            break;
        }
        // (Of those before 1901 the last.)
        let t = t.max(i64::from(i32::MIN));
        z.changes.retain(|x| x.0 != t);
        z.changes.push((t, k));
    }
    if w == 8 {
        let rule = b.get(at + size(n, w) + 1..)?.split(|c| *c == b'\n').next()?;
        follow(&mut z, std::str::from_utf8(rule).ok()?)?;
    }
    (!z.kinds.is_empty()).then_some(z)
}

/// The changes after the last in the file, by its rule
/// (`GMT0BST,M3.5.0/1,M10.5.0`).
fn follow(z: &mut Zone, rule: &str) -> Option<()> {
    let mut parts = rule.split(',');
    let mut r = parts.next()?;
    let (Some(from), Some(to)) = (parts.next(), parts.next()) else { return Some(()) };
    let std = name(&mut r)?;
    let std_east = -clock(&mut r)?;
    let dst = name(&mut r)?;
    let dst_east = if r.is_empty() { std_east + 3600 } else { -clock(&mut r)? };
    let mut kind = |east: i64, dst: bool, name: String| {
        let k = (east as i32, dst, name);
        z.kinds.iter().position(|x| *x == k).unwrap_or_else(|| {
            z.kinds.push(k);
            z.kinds.len() - 1
        })
    };
    let (std, dst) = (kind(std_east, false, std), kind(dst_east, true, dst));
    let last = z.changes.last().map_or(i64::from(i32::MIN), |x| x.0);
    let mut more = Vec::new();
    for y in 1970..=LAST_YEAR {
        more.push((day(from, y)? - std_east, dst));
        more.push((day(to, y)? - dst_east, std));
    }
    more.sort();
    z.changes.extend(more.into_iter().filter(|x| x.0 > last && x.0 <= i64::from(i32::MAX)));
    Some(())
}

fn name(r: &mut &str) -> Option<String> {
    let (n, rest) = match r.strip_prefix('<') {
        Some(x) => x.split_once('>')?,
        None => r.split_at(r.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(r.len())),
    };
    *r = rest;
    (!n.is_empty()).then(|| n.to_string())
}

/// `[+-]h[:mm[:ss]]` in seconds.
fn clock(r: &mut &str) -> Option<i64> {
    let (sign, x) = match r.as_bytes().first()? {
        b'-' => (-1, &r[1..]),
        b'+' => (1, &r[1..]),
        _ => (1, *r),
    };
    let (t, rest) = x.split_at(x.find(|c: char| !c.is_ascii_digit() && c != ':').unwrap_or(x.len()));
    *r = rest;
    let mut s = 0;
    for (p, by) in t.split(':').zip([3600, 60, 1]) {
        s += p.parse::<i64>().ok()? * by;
    }
    Some(sign * s)
}

/// The local second a rule of the year `y` means: `Mm.w.d`, `Jn` or `n`,
/// and `/time` (02:00 without it).
fn day(rule: &str, y: i64) -> Option<i64> {
    let (d, t) = rule.split_once('/').unwrap_or((rule, "2"));
    let time = clock(&mut &*t)?;
    let days = if let Some(m) = d.strip_prefix('M') {
        let mut p = m.split('.').map(|x| x.parse::<i64>().ok());
        let (m, w, wd) = (p.next()??, p.next()??, p.next()??);
        let first = days_of(y, m, 1);
        // (1970-01-01 was a Thursday, day 4.)
        let mut d = first + (wd - (first + 4)).rem_euclid(7) + 7 * (w - 1);
        let next = if m == 12 { days_of(y + 1, 1, 1) } else { days_of(y, m + 1, 1) };
        while d >= next {
            d -= 7;
        }
        d
    } else if let Some(n) = d.strip_prefix('J') {
        let n = n.parse::<i64>().ok()?;
        let leap = days_of(y, 3, 1) - days_of(y, 2, 1) == 29;
        days_of(y, 1, 1) + n - 1 + i64::from(leap && n >= 60)
    } else {
        days_of(y, 1, 1) + d.parse::<i64>().ok()?
    };
    Some(days * 86_400 + time)
}

/// Days since 1970-01-01.
fn days_of(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let yoe = y.rem_euclid(400);
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// The zones under `dir`, by name.
fn collect(dir: &Path, at: &str, out: &mut BTreeMap<String, Zone>) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let Ok(file) = e.file_name().into_string() else { continue };
        // (The same again, that with leap seconds, and what this machine is
        // set to.)
        if at.is_empty() && matches!(file.as_str(), "posix" | "right" | "localtime" | "posixrules") {
            continue;
        }
        let name = if at.is_empty() { file } else { format!("{}/{}", at, file) };
        let meta = std::fs::metadata(e.path())?;
        if meta.is_dir() {
            collect(&e.path(), &name, out)?;
        } else if meta.len() < 1 << 20 && name.len() <= 64 {
            if let Some(z) = read(&std::fs::read(e.path())?) {
                out.insert(name, z);
            }
        }
    }
    Ok(())
}

/// Rows in one INSERT.
const ROWS: usize = 5000;

pub fn load(members: Vec<Member>, dir: &str) {
    let mut all = BTreeMap::new();
    if let Err(e) = collect(Path::new(dir), "", &mut all) {
        die(&format!("{}: {}", dir, e));
    }
    if all.is_empty() {
        die(&format!("no time zones in {} (the package tzdata has them)", dir));
    }
    let mut c = SqlConn::new(members);
    let mut run = |sql: &str| -> String {
        let r = c.run("mysql", sql);
        if field(&r, "ok") != Some("true") {
            // (Nothing uses rows that no name leads to: the next run takes
            // them away.)
            die(&format!("the time zones were not loaded, those before are still there: {}", r));
        }
        r
    };
    nadb_sql::tz::TABLES.iter().for_each(|t| {
        run(t);
    });
    // New numbers, so that the names can go over to them in one statement.
    let max = |r: String| r.split_once("\"rows\":[[").and_then(|x| x.1.split(']').next()?.trim_matches('"').parse::<u64>().ok()).unwrap_or(0);
    let old = ["time_zone", "time_zone_name", "time_zone_transition", "time_zone_transition_type"].map(|t| max(run(&format!("SELECT COALESCE(MAX(Time_zone_id), 0) FROM {}", t)))).into_iter().max().unwrap_or(0);
    let mut ids: BTreeMap<&Zone, u64> = BTreeMap::new();
    for z in all.values() {
        let next = old + 1 + ids.len() as u64;
        ids.entry(z).or_insert(next);
    }
    let zones = ids.values().map(|id| format!("({},'N')", id)).collect::<Vec<_>>();
    let kinds = ids.iter().flat_map(|(z, id)| z.kinds.iter().enumerate().map(move |(i, (east, dst, n))| format!("({},{},{},{},'{}')", id, i, east, *dst as u8, n.chars().filter(|c| c.is_ascii_alphanumeric() || "+-".contains(*c)).take(8).collect::<String>()))).collect::<Vec<_>>();
    let changes = ids.iter().flat_map(|(z, id)| z.changes.iter().map(move |(t, k)| format!("({},{},{})", id, t, k))).collect::<Vec<_>>();
    for (t, rows) in [("time_zone", &zones), ("time_zone_transition_type", &kinds), ("time_zone_transition", &changes)] {
        for r in rows.chunks(ROWS) {
            run(&format!("INSERT INTO {} VALUES {}", t, r.join(",")));
        }
    }
    let names = all.iter().map(|(n, z)| format!("({},{})", crate::auth::lit(n), ids[z])).collect::<Vec<_>>();
    run(&format!("REPLACE INTO time_zone_name VALUES {}", names.join(",")));
    for t in ["time_zone_name", "time_zone_transition", "time_zone_transition_type", "time_zone"] {
        while !matches!(field(&run(&format!("DELETE FROM {} WHERE Time_zone_id <= {} LIMIT {}", t, old, ROWS)), "affected"), None | Some("0")) {}
    }
    println!("{} time zones from {} ({} sets of rules, {} changes of the clock)", all.len(), dir, ids.len(), changes.len());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file as `zic -b slim` writes it: one change and a rule.
    fn file(changes: &[(i64, u8)], kinds: &[(i32, u8, u8)], names: &[u8], rule: &str) -> Vec<u8> {
        let head = |n: [u32; 6]| [b"TZif2".to_vec(), vec![0; 15], n.iter().flat_map(|x| x.to_be_bytes()).collect()].concat();
        let mut b = head([0, 0, 0, 0, 1, 1]);
        b.extend([0; 7]);
        b.extend(head([0, 0, 0, changes.len() as u32, kinds.len() as u32, names.len() as u32]));
        changes.iter().for_each(|c| b.extend(c.0.to_be_bytes()));
        changes.iter().for_each(|c| b.push(c.1));
        kinds.iter().for_each(|k| {
            b.extend(k.0.to_be_bytes());
            b.extend([k.1, k.2]);
        });
        b.extend(names);
        b.extend(format!("\n{}\n", rule).bytes());
        b
    }

    #[test]
    fn a_rule_gives_the_years_to_come() {
        let z = read(&file(&[(-5_000_000_000, 0), (828_234_000, 1), (846_378_000, 0)], &[(0, 0, 0), (3600, 1, 4)], b"GMT\0BST\0", "GMT0BST,M3.5.0/1,M10.5.0")).unwrap();
        assert_eq!(z.kinds, [(0, false, "GMT".to_string()), (3600, true, "BST".to_string())]);
        assert_eq!(z.changes[0], (i64::from(i32::MIN), 0));
        // (The last two as in MySQL's tables.)
        assert_eq!(z.changes[z.changes.len() - 2..], [(2_121_901_200, 1), (2_140_045_200, 0)]);
        assert_eq!(z.changes.iter().filter(|c| (1_767_225_600..1_798_761_600).contains(&c.0)).copied().collect::<Vec<_>>(), [(1_774_746_000, 1), (1_792_890_000, 0)]);
        // South of the equator, hours of its own, and no summer time.
        let z = read(&file(&[], &[(37_800, 0, 0), (39_600, 1, 6)], b"+1030\0+11\0", "<+1030>-10:30<+11>-11,M10.1.0,M4.1.0")).unwrap();
        assert_eq!(z.changes.iter().filter(|c| (1_767_225_600..1_798_761_600).contains(&c.0)).copied().collect::<Vec<_>>(), [(1_775_314_800, 0), (1_791_041_400, 1)]);
        let z = read(&file(&[(-1_000, 0)], &[(32_400, 0, 0)], b"JST\0", "JST-9")).unwrap();
        assert_eq!(z.changes, [(-1_000, 0)]);
        assert_eq!(read(b"# a text"), None);
    }

    #[test]
    fn days_of_a_rule() {
        let at = |r: &str, y: i64| day(r, y).unwrap() - days_of(y, 1, 1) * 86_400;
        assert_eq!(at("0/0", 2026), 0);
        assert_eq!(at("J60", 2024), 60 * 86_400 + 7200);
        assert_eq!(at("J60", 2026), 59 * 86_400 + 7200);
        assert_eq!(at("59/-1", 2026), 59 * 86_400 - 3600);
    }
}
