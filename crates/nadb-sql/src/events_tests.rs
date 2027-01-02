use super::*;
use crate::testkit::Db;

const DAY: i64 = 86_400;

fn at(t: &str) -> i64 {
    seconds(t).unwrap()
}

fn event(plan: Plan) -> Event {
    let runs = Arc::new(Procedure::of_event("app", "e", "root@%".into(), String::new(), String::new(), "DO 1").unwrap());
    Event { name: "app.e".into(), plan, preserve: false, status: Status::Enabled, comment: String::new(), since: 0, created: String::new(), altered: String::new(), zone: "SYSTEM".into(), offset: 0, runs }
}

fn every(step: (i64, i64), starts: i64, ends: Option<i64>) -> Event {
    event(Plan::Every { n: "1".into(), unit: "X".into(), step, starts, ends })
}

/// Each moment once, whoever asks and however often.
#[test]
fn each_moment_is_due_once() {
    let e = every((0, 10), 1000, Some(1030));
    assert_eq!(e.due(999, None), Due::Wait(Some(1000)));
    let (mut ran, mut got) = (None, Vec::new());
    for now in 1000..1100 {
        for _ in 0..2 {
            match e.due(now, ran) {
                Due::Now(t, over) => {
                    got.push((t, over));
                    ran = Some(t);
                }
                Due::Over => assert!(now >= 1030),
                Due::Wait(t) => assert!(t.unwrap() > now),
            }
        }
    }
    assert_eq!(got, [(1000, false), (1010, false), (1020, false), (1030, true)]);
    // What was missed is not made up for, but for the last one, and that
    // only for a while. A clock that is behind runs none again.
    assert_eq!(e.due(1025, None), Due::Now(1020, false));
    assert_eq!(e.due(1012, Some(1020)), Due::Wait(Some(1020)));
    assert_eq!(every((0, DAY), 1000, None).due(1000 + DAY + LATE, None), Due::Now(1000 + DAY, false));
    assert_eq!(every((0, DAY), 1000, None).due(1001 + DAY + LATE, None), Due::Wait(Some(1000 + 2 * DAY)));
    // Nor what came before it was made, or changed.
    let late = Event { since: 1011, ..every((0, 10), 1000, None) };
    assert_eq!(late.due(1015, None), Due::Wait(Some(1020)));
    // One that runs once runs whenever it can.
    let once = event(Plan::At(1000));
    assert_eq!((once.due(999, None), once.due(1000 + 9 * DAY, None), once.due(1000, Some(1000))), (Due::Wait(Some(1000)), Due::Now(1000, true), Due::Over));
    assert_eq!(Event { status: Status::Disabled, ..event(Plan::At(1000)) }.due(2000, None), Due::Wait(None));
}

/// By the calendar of its own zone, and from its start each time.
#[test]
fn months_go_by_the_calendar() {
    let from = at("2027-01-31 10:00:00");
    let slots = |step, east| (0..4).map(|k| written(Plan::slot(from, step, k, east))).collect::<Vec<_>>();
    assert_eq!(slots((1, 0), 0), ["2027-01-31 10:00:00", "2027-02-28 10:00:00", "2027-03-31 10:00:00", "2027-04-30 10:00:00"]);
    assert_eq!(slots((12, 0), 0)[1], "2028-01-31 10:00:00");
    // (There it is 1 February: 1 March, 1 April.)
    assert_eq!(slots((1, 0), 15 * 3600)[1..3], ["2027-02-28 10:00:00", "2027-03-31 10:00:00"]);
    for (step, now, k) in [((1, 0), "2027-02-28 09:59:59", 0), ((1, 0), "2027-02-28 10:00:00", 1), ((3, 0), "2037-01-31 10:00:00", 40), ((0, 7 * DAY), "2027-02-07 10:00:00", 1), ((1, 0), "2027-01-31 09:59:59", -1)] {
        assert_eq!(Plan::last(from, step, at(now), 0), k, "{now}");
    }
}

#[test]
fn kept_shown_and_dropped() {
    let d = Db::new();
    d.ok("CREATE TABLE t (id INT PRIMARY KEY, n INT)");
    d.ok("CREATE EVENT e ON SCHEDULE EVERY '1:30' HOUR_MINUTE STARTS '2030-01-02 10:00:00' ENDS '2031-01-01' COMMENT 'it''s' DO BEGIN DECLARE a INT DEFAULT 1; INSERT INTO t VALUES (a, 2); END");
    let made = d.q("SHOW CREATE EVENT e");
    assert!(made.contains("EVENT `e` ON SCHEDULE EVERY '1:30' HOUR_MINUTE STARTS '2030-01-02 10:00:00' ENDS '2031-01-01 00:00:00' ON COMPLETION NOT PRESERVE ENABLE COMMENT 'it''s' DO BEGIN DECLARE a INT DEFAULT 1; INSERT INTO t VALUES (a, 2); END"), "{made}");
    // Its own text makes it again.
    let text = made[made.find("CREATE DEFINER").unwrap()..made.rfind(" END").unwrap() + 4].to_string();
    d.ok("DROP EVENT e");
    d.ok(&text);
    assert!(d.q("SHOW CREATE EVENT e").contains(&text));
    for (sql, err) in [
        ("CREATE EVENT E ON SCHEDULE EVERY 1 DAY DO DO 1", "Event 'E' already exists"),
        ("CREATE EVENT f ON SCHEDULE EVERY 0 DAY DO DO 1", "INTERVAL is either not positive or too big"),
        ("CREATE EVENT f ON SCHEDULE EVERY NULL DAY DO DO 1", "Incorrect INTERVAL value: 'NULL'"),
        ("CREATE EVENT f ON SCHEDULE AT 'abc' DO DO 1", "Incorrect AT value: 'abc'"),
        ("CREATE EVENT f ON SCHEDULE EVERY 1 DAY STARTS '2030-01-02' ENDS '2030-01-01' DO DO 1", "ENDS is either invalid or before STARTS"),
        ("CREATE EVENT f ON SCHEDULE EVERY 1 DAY DO CREATE EVENT g ON SCHEDULE EVERY 1 DAY DO DO 1", "Recursion of EVENT DDL statements is forbidden when body is present"),
        ("ALTER EVENT nope DISABLE", "Unknown event 'nope'"),
        ("ALTER EVENT e ON SCHEDULE AT '2000-01-01'", "Event execution time is in the past and ON COMPLETION NOT PRESERVE is set. The event was not changed. Specify a time in the future."),
        ("DROP EVENT nope", "Unknown event 'nope'"),
    ] {
        assert!(d.err(sql).contains(err), "{sql}: {}", d.err(sql));
    }
    assert_eq!(d.q("SHOW CREATE EVENT nope"), "ERR Unknown event 'nope'");
    d.ok("DROP EVENT IF EXISTS nope");
    d.ok("ALTER EVENT e DISABLE");
    d.ok("ALTER EVENT e RENAME TO g COMMENT '' DO DO 2");
    assert_eq!(d.q("SELECT EVENT_NAME, EVENT_DEFINITION, INTERVAL_VALUE, INTERVAL_FIELD, STATUS, LAST_EXECUTED FROM information_schema.EVENTS"), "g|DO 2|'1:30'|HOUR_MINUTE|DISABLED|NULL");
    d.ok("CREATE EVENT past ON SCHEDULE AT '2000-01-01' DO DO 1");
    assert_eq!(d.q("SELECT COUNT(*) FROM information_schema.EVENTS"), "1");
    d.ok("DROP EVENT g");
    // In the zone of who makes it, whatever the zone of who looks.
    let east = Session { time_zone: "+05:00".into(), offset: 300, ..d.s.clone() };
    d.run_as("CREATE EVENT z ON SCHEDULE AT CURRENT_TIMESTAMP + INTERVAL 1 HOUR DO DO 1", &east).unwrap();
    let Plan::At(t) = d.cat().events["app.z"].plan else { panic!("no time") };
    assert_eq!(written(t), d.q("SELECT UTC_TIMESTAMP + INTERVAL 1 HOUR"));
    assert_eq!(d.q("SELECT TIME_ZONE, EXECUTE_AT = NOW() + INTERVAL 6 HOUR FROM information_schema.EVENTS"), "+05:00|1");
}

/// The claim: once for a moment, and never for an event that has changed.
#[test]
fn a_moment_is_claimed_once() {
    let d = Db::new();
    d.ok("CREATE EVENT e ON SCHEDULE EVERY 1 DAY DO DO 1");
    d.ok("CREATE EVENT once ON SCHEDULE AT '2090-01-01' ON COMPLETION PRESERVE DO DO 1");
    d.ok("CREATE EVENT gone ON SCHEDULE AT '2090-01-01' DO DO 1");
    let take = |name: &str, slot, over| {
        let cat = d.cat();
        let of = cat.events[name].altered.clone();
        let (b, o) = claim(&Claim { name: name.into(), of, slot, over }, &cat, &d).unwrap();
        assert!(over || !b.touches_catalog(), "a run makes no node load its catalog anew");
        d.apply(&b);
        o.affected
    };
    assert_eq!([take("app.e", Some(50), false), take("app.e", Some(50), false), take("app.e", Some(40), false), take("app.e", Some(60), false)], [1, 0, 0, 1]);
    // What a new Peacekeeper clears, and what each node reads, is other keys.
    let k = ran_key("app.e");
    assert!(d.data().contains_key(&k) && !crate::rules::is_mark(&k));
    for other in [crate::rules::marks(&d), vec![view_key(""), crate::catalog::catalog_altering_prefix(), crate::catalog::catalog_table_key("")]].concat() {
        assert!(!k.starts_with(&other[..7]), "{other:?}");
    }
    assert_eq!([take("app.once", Some(50), true), take("app.once", Some(50), true)], [1, 0]);
    assert_eq!(take("app.gone", Some(50), true), 1);
    assert_eq!(d.q("SELECT EVENT_NAME, STATUS, LAST_EXECUTED FROM information_schema.EVENTS"), "e|ENABLED|1970-01-01 00:01:00, once|DISABLED|1970-01-01 00:00:50");
    let other = Claim { name: "app.e".into(), of: "before".into(), slot: Some(90), over: true };
    let (b, o) = claim(&other, &d.cat(), &d).unwrap();
    assert!(b.changes.is_empty() && o.affected == 0);
}

/// What ran stays known, whatever an ALTER changes: no moment runs again.
#[test]
fn an_alter_forgets_no_run() {
    let d = Db::new();
    let now = seconds(&d.q("SELECT UTC_TIMESTAMP")).unwrap();
    let at = written(now);
    let claimed = |name: &str| {
        let cat = d.cat();
        let e = cat.events[name].clone();
        // (As a Peacekeeper that remembers nothing itself.)
        match e.due(now, None) {
            Due::Now(t, over) => {
                let (b, o) = claim(&Claim { name: name.into(), of: e.altered.clone(), slot: Some(t), over }, &cat, &d).unwrap();
                d.apply(&b);
                o.affected
            }
            _ => 0,
        }
    };
    for alter in ["COMMENT 'x'", "DO DO 2", &format!("ON SCHEDULE EVERY 2 HOUR STARTS '{at}'"), "ON SCHEDULE EVERY 1 MINUTE", &format!("ON SCHEDULE AT '{at}' ON COMPLETION PRESERVE"), "ON COMPLETION PRESERVE", "RENAME TO r", "DISABLE"] {
        d.ok(&format!("CREATE EVENT e ON SCHEDULE EVERY 1 HOUR STARTS '{at}' DO DO 1"));
        assert_eq!(claimed("app.e"), 1, "{alter}");
        for _ in 0..3 {
            d.ok(&format!("ALTER EVENT e {alter}"));
            let name = if alter.starts_with("RENAME") { "r" } else { "e" };
            if alter == "DISABLE" {
                d.ok("ALTER EVENT e ENABLE");
            }
            assert_eq!(claimed(&format!("app.{name}")), 0, "{alter}");
            assert_eq!(d.q("SELECT LAST_EXECUTED FROM information_schema.EVENTS"), at, "{alter}");
            if name == "r" {
                d.ok("ALTER EVENT r RENAME TO e");
            }
        }
        d.ok("DROP EVENT e");
    }
    // One made anew is another one, as in MySQL.
    d.ok(&format!("CREATE EVENT e ON SCHEDULE EVERY 1 HOUR STARTS '{at}' DO DO 1"));
    assert_eq!([claimed("app.e"), claimed("app.e")], [1, 0]);
    d.ok("DROP EVENT e");
    d.ok(&format!("CREATE EVENT e ON SCHEDULE EVERY 1 HOUR STARTS '{at}' DO DO 1"));
    assert_eq!([claimed("app.e"), claimed("app.e")], [1, 0]);
    // A moment that is due and not claimed yet is not lost by a comment; one
    // that passed while it was DISABLED is not made up for.
    let e = d.cat().events["app.e"].clone();
    let before = Event { since: now - 9, plan: Plan::Every { n: "1".into(), unit: "HOUR".into(), step: (0, 3600), starts: now - 5, ends: None }, name: e.name.clone(), comment: String::new(), created: e.created.clone(), altered: "before".into(), zone: e.zone.clone(), runs: e.runs.clone(), ..*e };
    let mut b = Batch::default();
    b.put(key("app.late"), Event { name: "app.late".into(), ..before }.encode());
    d.apply(&b);
    d.ok("ALTER EVENT late COMMENT 'x'");
    assert!(matches!(d.cat().events["app.late"].due(now, None), Due::Now(..)));
    d.ok("ALTER EVENT late DISABLE");
    d.ok("ALTER EVENT late ENABLE");
    assert!(matches!(d.cat().events["app.late"].due(now, None), Due::Wait(Some(_))));
}
