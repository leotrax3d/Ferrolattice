//! Opt-in performance probe (`FERROLATTICE_BENCH=1`, see CLAUDE.md).
//!
//! Drives the real UI with synthetic wheel events (layout and drawing
//! included) and prints CPU time, event-loop stalls and memory per phase to
//! stderr. Used with the mock backend; contains no message content.

// A measuring tool: numeric casts here are for statistics only.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::WindowEvent;
use slint::{ComponentHandle as _, LogicalPosition, Model as _, Timer, TimerMode};

use crate::{AppState, MainWindow};

const TICK: Duration = Duration::from_millis(16);

/// True if the probe was requested.
pub fn enabled() -> bool {
    std::env::var_os("FERROLATTICE_BENCH").is_some()
}

/// Process CPU time (user + system) in seconds.
fn cpu_seconds() -> f64 {
    let Ok(stat) = std::fs::read_to_string("/proc/self/stat") else {
        return 0.0;
    };
    // Fields after the parenthesized name: state is field 3, utime 14, stime 15.
    let rest = stat.rsplit(')').next().unwrap_or_default();
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let ticks = |i: usize| {
        fields
            .get(i)
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(0.0)
    };
    (ticks(11) + ticks(12)) / 100.0
}

/// (RSS, PSS) in MB.
fn memory_mb() -> (f64, f64) {
    let text = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap_or_default();
    let kb = |key: &str| {
        text.lines()
            .find(|l| l.starts_with(key))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(0.0)
            / 1024.0
    };
    (kb("Rss:"), kb("Pss:"))
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    WaitRooms,
    Idle,
    ListScroll,
    OpenChat,
    TimelineScroll,
    Done,
}

struct Run {
    phase: Phase,
    started: Instant,
    phase_start: Instant,
    cpu_start: f64,
    last_tick: Instant,
    gaps: Vec<f64>,
    sent: u32,
    direction: f64,
}

impl Run {
    fn enter(&mut self, phase: Phase) {
        self.phase = phase;
        self.phase_start = Instant::now();
        self.cpu_start = cpu_seconds();
        self.gaps.clear();
        self.sent = 0;
        self.direction = -1.0;
    }

    fn report(&self, name: &str, extra: &str) {
        let wall = self.phase_start.elapsed().as_secs_f64();
        let cpu = cpu_seconds() - self.cpu_start;
        let mut gaps = self.gaps.clone();
        gaps.sort_by(f64::total_cmp);
        let pick = |q: f64| {
            gaps.get(((gaps.len() as f64) * q) as usize)
                .or(gaps.last())
                .copied()
                .unwrap_or(0.0)
        };
        let (rss, pss) = memory_mb();
        eprintln!(
            "bench {name}: wall {wall:.1}s cpu {:.0}% ticks {} gap(ms) p50 {:.1} p95 {:.1} max {:.1} rss {rss:.0}MB pss {pss:.0}MB {extra}",
            100.0 * cpu / wall.max(0.001),
            gaps.len(),
            pick(0.5),
            pick(0.95),
            gaps.last().copied().unwrap_or(0.0),
        );
    }
}

/// Starts the probe; keep the returned timer alive.
pub fn start(window: &MainWindow, process_start: Instant) -> Timer {
    let weak = window.as_weak();
    let secs = |name: &str, default: u64| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    };
    // `FERROLATTICE_BENCH_DEEP`: scroll the timeline only upwards, to the start
    // of the 10,000 messages (memory when paginating far back).
    let deep = std::env::var_os("FERROLATTICE_BENCH_DEEP").is_some();
    let idle = Duration::from_secs(secs("FERROLATTICE_BENCH_IDLE", 10));
    let scroll = Duration::from_secs(secs("FERROLATTICE_BENCH_SCROLL", 6));
    let run = Rc::new(RefCell::new(Run {
        phase: Phase::WaitRooms,
        started: process_start,
        phase_start: Instant::now(),
        cpu_start: 0.0,
        last_tick: Instant::now(),
        gaps: Vec::new(),
        sent: 0,
        direction: -1.0,
    }));
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, TICK, move || {
        let Some(window) = weak.upgrade() else { return };
        let app = window.global::<AppState>();
        let mut run = run.borrow_mut();
        let now = Instant::now();
        let gap = now.duration_since(run.last_tick).as_secs_f64() * 1000.0;
        run.last_tick = now;
        let size = window.window().size().to_logical(window.window().scale_factor());
        let wheel = |x: f32, y: f32, run: &mut Run| {
            if deep && run.phase == Phase::TimelineScroll && run.sent == 0 {
                run.direction = 1.0;
            }
            // Reverse every 2 s so that the content never runs out.
            if run.sent.is_multiple_of(120) && !(deep && run.phase == Phase::TimelineScroll) {
                run.direction = -run.direction;
            }
            run.sent += 1;
            window.window().dispatch_event(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(x, y),
                delta_x: 0.0,
                delta_y: 90.0 * run.direction as f32,
            });
        };
        match run.phase {
            Phase::WaitRooms => {
                if app.get_rooms().row_count() >= 20 {
                    let t = run.started.elapsed().as_millis();
                    let (rss, pss) = memory_mb();
                    eprintln!("bench startup: room list filled {t} ms after process start, rss {rss:.0}MB pss {pss:.0}MB");
                    run.enter(Phase::Idle);
                }
            }
            Phase::Idle => {
                run.gaps.push(gap);
                if run.phase_start.elapsed() >= idle {
                    run.report("idle", &format!("rooms {}", app.get_rooms().row_count()));
                    run.enter(Phase::ListScroll);
                }
            }
            Phase::ListScroll => {
                run.gaps.push(gap);
                wheel(size.width.min(380.0) / 2.0, size.height / 2.0, &mut run);
                if run.phase_start.elapsed() >= scroll {
                    run.report("chat-list scroll", &format!("rooms {}", app.get_rooms().row_count()));
                    app.invoke_open_first_chat();
                    run.enter(Phase::OpenChat);
                }
            }
            Phase::OpenChat => {
                run.gaps.push(gap);
                if run.phase_start.elapsed() >= Duration::from_secs(3) {
                    run.report("open large room", &format!("rows {}", app.get_timeline().row_count()));
                    run.enter(Phase::TimelineScroll);
                }
            }
            Phase::TimelineScroll => {
                run.gaps.push(gap);
                wheel(size.width - 200.0, size.height / 2.0, &mut run);
                if run.phase_start.elapsed() >= scroll {
                    run.report("timeline scroll", &format!("rows {}", app.get_timeline().row_count()));
                    run.enter(Phase::Done);
                    let _ = slint::quit_event_loop();
                }
            }
            Phase::Done => {}
        }
    });
    timer
}
