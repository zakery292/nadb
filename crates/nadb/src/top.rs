//! `nadb top`: a live terminal dashboard for the cluster.
//!
//! One poller thread per node asks for STATUS every 250 ms (a dead node only
//! slows its own thread). The UI thread derives write rate, lag and events
//! (failovers, nodes going down and coming back) from successive samples.
//! `--once` samples for a moment and prints a single frame as plain text.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::prelude::*;
use ratatui::widgets::{Block, Cell, List, ListItem, Paragraph, Row, Sparkline, Table};

use crate::cluster::Member;
use crate::{field, request};

#[derive(Clone, Default)]
struct Snap {
    up: bool,
    seen: bool,
    role: String,
    kind: String,
    term: u64,
    last: u64,
    flushed: u64,
    commit: u64,
    applied: u64,
    tables: u64,
}

fn parse_snap(r: &str) -> Snap {
    let n = |k| field(r, k).and_then(|v| v.parse().ok()).unwrap_or(0);
    Snap {
        up: true,
        seen: true,
        role: field(r, "role").unwrap_or("?").to_string(),
        kind: field(r, "kind").unwrap_or("?").to_string(),
        term: n("term"),
        last: n("last"),
        flushed: n("flushed"),
        commit: n("commit"),
        applied: n("applied"),
        tables: n("tables"),
    }
}

struct Ui {
    members: Vec<Member>,
    prev: Vec<Snap>,
    cur: Vec<Snap>,
    rate: VecDeque<u64>,
    peak: u64,
    prev_commit: Option<(u32, u64, Instant)>,
    leader: Option<(u32, u64)>,
    leaderless_since: Option<Instant>,
    events: VecDeque<(String, Color)>,
}

const SAMPLES: usize = 480; // 2 Hz → 4 minutes of history

impl Ui {
    fn event(&mut self, text: String, color: Color) {
        let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) % 86_400;
        self.events.push_front((format!("{:02}:{:02}:{:02}  {}", secs / 3600, secs / 60 % 60, secs % 60, text), color));
        self.events.truncate(200);
    }

    fn update(&mut self, snaps: Vec<Snap>) {
        self.prev = std::mem::replace(&mut self.cur, snaps);
        let now = Instant::now();
        for i in 0..self.members.len() {
            let (p, c, id) = (&self.prev[i], &self.cur[i], self.members[i].id);
            if !c.seen {
                continue;
            }
            if p.seen && p.up && !c.up {
                self.event(format!("node {} DOWN (no answer)", id), Color::Red);
            } else if p.seen && !p.up && c.up {
                self.event(format!("node {} is back, {}", id, c.role), Color::Green);
            } else if p.up && c.up && p.role != c.role && c.role != "peacekeeper" {
                self.event(format!("node {}: {} → {}", id, p.role, c.role), Color::Gray);
            }
        }
        // Peacekeeper: the up node claiming the role with the highest term.
        let leader = self
            .members
            .iter()
            .zip(&self.cur)
            .filter(|(_, s)| s.up && s.role == "peacekeeper")
            .max_by_key(|(_, s)| s.term)
            .map(|(m, s)| (m.id, s.term));
        match (self.leader, leader) {
            (_, Some(l)) if Some(l) != self.leader => {
                let gap = self.leaderless_since.take().map(|t| format!(" after ≈{} ms without one", t.elapsed().as_millis())).unwrap_or_default();
                self.event(format!("node {} is Peacekeeper, term {}{}", l.0, l.1, gap), Color::Yellow);
                self.leader = Some(l);
            }
            (Some(_), None) => {
                self.leaderless_since.get_or_insert(now);
                self.event("no Peacekeeper: writes are paused until an election".into(), Color::Red);
                self.leader = None;
            }
            _ => {}
        }
        // Write rate from the Peacekeeper's commit index.
        let mut rate = 0;
        if let Some((id, _)) = self.leader {
            let idx = self.members.iter().position(|m| m.id == id).unwrap();
            let commit = self.cur[idx].commit;
            if let Some((pid, pc, pt)) = self.prev_commit {
                let dt = now.duration_since(pt).as_secs_f64();
                if pid == id && commit >= pc && dt > 0.05 {
                    rate = ((commit - pc) as f64 / dt) as u64;
                }
            }
            self.prev_commit = Some((id, commit, now));
        } else {
            self.prev_commit = None;
        }
        self.peak = self.peak.max(rate);
        self.rate.push_back(rate);
        if self.rate.len() > SAMPLES {
            self.rate.pop_front();
        }
    }

    fn leader_last(&self) -> Option<u64> {
        let (id, _) = self.leader?;
        let idx = self.members.iter().position(|m| m.id == id)?;
        Some(self.cur[idx].last)
    }

    fn draw(&self, f: &mut Frame) {
        let n = self.members.len() as u16;
        let [head, table, spark, log] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(n + 3),
            Constraint::Length(8),
            Constraint::Min(3),
        ])
        .areas(f.area());

        let now_rate = self.rate.back().copied().unwrap_or(0);
        let leader = match self.leader {
            Some((id, t)) => Span::styled(format!("node {} (term {})", id, t), Style::new().fg(Color::Yellow).bold()),
            None => Span::styled("none", Style::new().fg(Color::Red).bold()),
        };
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" nadb top ", Style::new().bg(Color::Yellow).fg(Color::Black).bold()),
                Span::raw(format!("  {} nodes · Peacekeeper: ", n)),
                leader,
                Span::raw(format!(" · {} writes/s · peak {}", thousands(now_rate), thousands(self.peak))),
                Span::styled("   q to quit", Style::new().fg(Color::DarkGray)),
            ])),
            head,
        );

        let leader_last = self.leader_last();
        let rows = self.members.iter().zip(&self.cur).map(|(m, s)| {
            let num = |v: u64| Cell::from(Text::from(thousands(v)).alignment(Alignment::Right));
            if !s.up {
                let label = if s.seen { "DOWN" } else { "…" };
                return Row::new(vec![
                    Cell::from(m.id.to_string()),
                    Cell::from(if m.kind == nadb_core::NodeKind::Data { "data" } else { "witness" }),
                    Cell::from(label).style(Style::new().fg(Color::Red).bold()),
                    Cell::from(""), Cell::from(""), Cell::from(""), Cell::from(""), Cell::from(""), Cell::from(""), Cell::from(""),
                    Cell::from(m.client_addr()).style(Style::new().fg(Color::DarkGray)),
                ]);
            }
            let role_style = match s.role.as_str() {
                "peacekeeper" => Style::new().fg(Color::Yellow).bold(),
                "follower" => Style::new().fg(Color::Blue),
                "witness" => Style::new().fg(Color::Gray),
                "candidate" => Style::new().fg(Color::Magenta),
                "recovering" => Style::new().fg(Color::Rgb(255, 150, 50)),
                _ => Style::new(),
            };
            // A witness stores metadata only, so its lag is measured on the log, not the data.
            let mine = if s.kind == "witness" { s.last } else { s.applied };
            let lag = leader_last.map(|l| l.saturating_sub(mine));
            let lag_cell = match lag {
                Some(0) => Cell::from(Text::from("0").alignment(Alignment::Right)).style(Style::new().fg(Color::Green)),
                Some(v) => Cell::from(Text::from(thousands(v)).alignment(Alignment::Right))
                    .style(Style::new().fg(if v < 1_000 { Color::Yellow } else { Color::Red })),
                None => Cell::from(Text::from("-").alignment(Alignment::Right)),
            };
            Row::new(vec![
                Cell::from(m.id.to_string()),
                Cell::from(s.kind.clone()),
                Cell::from(s.role.clone()).style(role_style),
                num(s.term),
                num(s.last),
                num(s.flushed),
                num(s.commit),
                num(s.applied),
                lag_cell,
                if s.kind == "witness" { Cell::from(Text::from("-").alignment(Alignment::Right)) } else { num(s.tables) },
                Cell::from(m.client_addr()).style(Style::new().fg(Color::DarkGray)),
            ])
        });
        let widths = [
            Constraint::Length(4),
            Constraint::Length(7),
            Constraint::Length(12),
            Constraint::Length(5),
            Constraint::Length(9),
            Constraint::Length(9),
            Constraint::Length(9),
            Constraint::Length(9),
            Constraint::Length(7),
            Constraint::Length(8),
            Constraint::Min(10),
        ];
        let header = Row::new(["node", "kind", "role", "term", "buffer", "on-disk", "commit", "applied", "lag", "tables", "address"]
            .map(|h| Cell::from(Text::from(h).alignment(if matches!(h, "node" | "kind" | "role" | "address") { Alignment::Left } else { Alignment::Right }))))
            .style(Style::new().bold().fg(Color::White));
        f.render_widget(Table::new(rows, widths).header(header).block(Block::bordered().title(" nodes ")), table);

        let inner_w = spark.width.saturating_sub(2) as usize;
        let data: Vec<u64> = self.rate.iter().skip(self.rate.len().saturating_sub(inner_w)).copied().collect();
        f.render_widget(
            Sparkline::default()
                .block(Block::bordered().title(format!(" writes/s, last {} s (max {}) ", data.len() / 2, thousands(data.iter().copied().max().unwrap_or(0)))))
                .data(&data)
                .style(Style::new().fg(Color::Cyan)),
            spark,
        );

        let items: Vec<ListItem> = self.events.iter().map(|(t, c)| ListItem::new(t.as_str()).style(Style::new().fg(*c))).collect();
        f.render_widget(List::new(items).block(Block::bordered().title(" events ")), log);
    }
}

fn thousands(v: u64) -> String {
    let s = v.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn start_pollers(members: &[Member]) -> Arc<Mutex<Vec<Snap>>> {
    let shared = Arc::new(Mutex::new(vec![Snap::default(); members.len()]));
    for (i, m) in members.iter().enumerate() {
        let (shared, addr) = (shared.clone(), m.client_addr());
        thread::spawn(move || loop {
            let t = Instant::now();
            let snap = match request(&addr, "STATUS") {
                Ok(r) if field(&r, "ok") == Some("true") => parse_snap(&r),
                _ => Snap { seen: true, ..Default::default() },
            };
            shared.lock().unwrap()[i] = snap;
            thread::sleep(Duration::from_millis(250).saturating_sub(t.elapsed()));
        });
    }
    shared
}

pub fn run(members: Vec<Member>, once: bool) {
    let shared = start_pollers(&members);
    let n = members.len();
    let mut ui = Ui {
        members,
        prev: vec![Snap::default(); n],
        cur: vec![Snap::default(); n],
        rate: VecDeque::new(),
        peak: 0,
        prev_commit: None,
        leader: None,
        leaderless_since: None,
        events: VecDeque::new(),
    };

    if once {
        for _ in 0..3 {
            thread::sleep(Duration::from_millis(500));
            ui.update(shared.lock().unwrap().clone());
        }
        let (w, h) = (110u16, 26u16);
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| ui.draw(f)).unwrap();
        let buf = term.backend().buffer();
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        for y in 0..h {
            let line: String = (0..w).map(|x| buf.cell((x, y)).map(|c| c.symbol()).unwrap_or(" ")).collect();
            if writeln!(out, "{}", line.trim_end()).is_err() {
                break; // reader went away (e.g. piped into head)
            }
        }
        return;
    }

    let mut terminal = ratatui::init();
    let mut next = Instant::now();
    let result = (|| -> std::io::Result<()> {
        loop {
            if Instant::now() >= next {
                ui.update(shared.lock().unwrap().clone());
                terminal.draw(|f| ui.draw(f))?;
                next = Instant::now() + Duration::from_millis(500);
            }
            if event::poll(next.saturating_duration_since(Instant::now()))? {
                match event::read()? {
                    Event::Key(k) => {
                        let ctrl_c = k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL);
                        if k.kind == KeyEventKind::Press && (matches!(k.code, KeyCode::Char('q') | KeyCode::Esc) || ctrl_c) {
                            return Ok(());
                        }
                    }
                    Event::Resize(..) => {
                        terminal.draw(|f| ui.draw(f))?;
                    }
                    _ => {}
                }
            }
        }
    })();
    ratatui::restore();
    if let Err(e) = result {
        eprintln!("nadb top: {}", e);
    }
}
