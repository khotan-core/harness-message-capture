use crate::agent;
use crate::capture::Offsets;
use crate::config::Config;
use crate::control;
use crate::picker;
use crate::spool::Spool;
use crate::throttle::ThrottleProfile;
use anyhow::{bail, Result};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{Duration, Instant};

const FOREST: &str = "\x1b[48;2;31;66;53m";
const CREAM: &str = "\x1b[38;2;239;226;199m";
const YELLOW: &str = "\x1b[38;2;255;236;136m";
const SKY: &str = "\x1b[38;2;185;217;227m";
const MUTED: &str = "\x1b[38;2;132;166;153m";
const RESET: &str = "\x1b[0m";
const FRAME_TIME: Duration = Duration::from_millis(125);
const SNAPSHOT_TIME: Duration = Duration::from_secs(1);

const MARK: [&str; 7] = [
    " ███████╗        ",
    " ██████╔╝ █████╗ ",
    " ████╔═╝████████║",
    " ════╝  ████████║",
    " ██████══███████║",
    "████████║═██████║",
    "════════╝ ══════╝",
];

const WORDMARK: [&str; 6] = [
    "██╗  ██╗██╗  ██╗ ██████╗ ████████╗ █████╗ ███╗   ██╗",
    "██║ ██╔╝██║  ██║██╔═══██╗╚══██╔══╝██╔══██╗████╗  ██║",
    "█████╔╝ ███████║██║   ██║   ██║   ███████║██╔██╗ ██║",
    "██╔═██╗ ██╔══██║██║   ██║   ██║   ██╔══██║██║╚██╗██║",
    "██║  ██╗██║  ██║╚██████╔╝   ██║   ██║  ██║██║ ╚████║",
    "╚═╝  ╚═╝╚═╝  ╚═╝ ╚═════╝    ╚═╝   ╚═╝  ╚═╝╚═╝  ╚═══╝",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    TogglePause,
    Resume,
    Stop,
    EditRepositories,
    Profile(ThrottleProfile),
    Quit,
    Ignore,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RouteState {
    label: String,
    pending: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    running: bool,
    paused: bool,
    profile: ThrottleProfile,
    tracked: usize,
    pending: usize,
    routes: Vec<RouteState>,
    allowed: Vec<String>,
    recent: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tone {
    Brand,
    Accent,
    Sky,
    Muted,
    Plain,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UiLine {
    text: String,
    tone: Tone,
}

impl UiLine {
    fn new(text: impl Into<String>, tone: Tone) -> UiLine {
        UiLine {
            text: text.into(),
            tone,
        }
    }
}

impl Snapshot {
    fn read() -> Result<Snapshot> {
        let cfg = Config::load()?;
        let tracked = Offsets::load().len();
        let queues = Spool::open().routes();
        let pending = queues.iter().map(|queue| queue.pending).sum();
        let routes = queues
            .into_iter()
            .filter(|queue| queue.pending > 0)
            .map(|queue| RouteState {
                label: queue.route.label,
                pending: queue.pending,
            })
            .collect();
        Ok(Snapshot {
            running: agent::is_loaded(),
            paused: cfg.paused,
            profile: cfg.throttle,
            tracked,
            pending,
            routes,
            allowed: cfg.allow_repos,
            recent: last_activity(),
        })
    }

    fn lifecycle(&self) -> &'static str {
        match (self.running, self.paused) {
            (true, true) => "PAUSED",
            (true, false) => "ACTIVE",
            (false, true) => "STOPPED + PAUSED",
            (false, false) => "STOPPED",
        }
    }

    fn render_lines(&self, width: usize, height: usize) -> Vec<UiLine> {
        let mut lines = Vec::new();
        if width >= 78 && height >= 28 {
            for (row, mark) in MARK.iter().enumerate() {
                let text = match row.checked_sub(MARK.len() - WORDMARK.len()) {
                    Some(word) => format!("  {mark}  {}", WORDMARK[word]),
                    None => format!("  {}", mark.trim_end()),
                };
                lines.push(UiLine::new(text, Tone::Brand));
            }
            lines.push(UiLine::new(
                "                     O B S E R V E R  ·  LOCAL MESSAGE CAPTURE",
                Tone::Accent,
            ));
        } else {
            lines.push(UiLine::new("  KHOTAN", Tone::Brand));
            lines.push(UiLine::new(
                "  O B S E R V E R  ·  LOCAL MESSAGE CAPTURE",
                Tone::Accent,
            ));
        }
        lines.push(UiLine::new("", Tone::Plain));

        let inner = width.saturating_sub(6).clamp(20, 88);
        let delivery = if self.pending == 0 {
            "CAUGHT UP".to_string()
        } else {
            format!("{} WAITING", grouped(self.pending))
        };
        let state = format!(
            "● {:<16}  ◆ {:<10}  ✓ {}",
            self.lifecycle(),
            self.profile.to_string().to_ascii_uppercase(),
            delivery
        );
        let progress = format!(
            "{} transcript files tracked · {} records waiting to upload",
            grouped(self.tracked),
            grouped(self.pending)
        );
        push_panel(
            &mut lines,
            inner,
            &[(state, Tone::Sky), (progress, Tone::Plain)],
        );
        lines.push(UiLine::new("", Tone::Plain));

        let mut workspace_rows = vec![(
            format!("INCLUDED WORKSPACES · {} · [E] EDIT", self.allowed.len()),
            Tone::Accent,
        )];
        if self.allowed.is_empty() {
            workspace_rows.push((
                "None included. Press E to choose identified repositories.".to_string(),
                Tone::Muted,
            ));
        } else if height < 24 {
            workspace_rows.push((
                self.allowed
                    .iter()
                    .map(|entry| workspace_label(entry))
                    .collect::<Vec<_>>()
                    .join(" · "),
                Tone::Plain,
            ));
        } else {
            let names: Vec<String> = self
                .allowed
                .iter()
                .map(|entry| workspace_label(entry))
                .collect();
            let column = inner.saturating_sub(3) / 2;
            for pair in names.chunks(2).take(4) {
                let left = format!("✓ {}", pair[0]);
                let row = match pair.get(1) {
                    Some(right) => format!("{}   ✓ {right}", pad(&left, column)),
                    None => left,
                };
                workspace_rows.push((row, Tone::Plain));
            }
            if names.len() > 8 {
                workspace_rows.push((format!("… {} more", names.len() - 8), Tone::Muted));
            }
        }
        push_panel(&mut lines, inner, &workspace_rows);

        if self.pending > 0 && height >= 30 {
            lines.push(UiLine::new("", Tone::Plain));
            let mut queue_rows = vec![("DELIVERY BACKLOG".to_string(), Tone::Accent)];
            for route in self.routes.iter().take(4) {
                queue_rows.push((
                    format!(
                        "{} · {} records waiting",
                        route.label,
                        grouped(route.pending)
                    ),
                    Tone::Plain,
                ));
            }
            if self.routes.len() > 4 {
                queue_rows.push((
                    format!("… {} more customer queues", self.routes.len() - 4),
                    Tone::Muted,
                ));
            }
            push_panel(&mut lines, inner, &queue_rows);
        }

        if height >= 20 {
            lines.push(UiLine::new("", Tone::Plain));
            let recent = self
                .recent
                .as_deref()
                .unwrap_or("No activity has been logged yet");
            push_panel(
                &mut lines,
                inner,
                &[
                    ("RECENT ACTIVITY".to_string(), Tone::Accent),
                    (recent.to_string(), Tone::Muted),
                ],
            );
        }

        lines.push(UiLine::new("", Tone::Plain));
        push_panel(
            &mut lines,
            inner,
            &[
                (
                    "[P] PAUSE/RESUME  [R] START  [S] STOP  [E] WORKSPACES  [Q] CLOSE".to_string(),
                    Tone::Accent,
                ),
                (
                    "[1] GENTLE       [2] BALANCED       [3] FAST  ·  Q keeps observer running"
                        .to_string(),
                    Tone::Muted,
                ),
            ],
        );
        lines
    }
}

pub fn run() -> Result<()> {
    ensure_interactive(picker::is_interactive())?;
    refresh_queue_routes();
    let mut terminal = DashboardTerminal::enter()?;
    let mut snapshot = Snapshot::read()?;
    let mut refreshed = Instant::now();
    let mut tick = 0u64;

    loop {
        if refreshed.elapsed() >= SNAPSHOT_TIME {
            snapshot = Snapshot::read()?;
            refreshed = Instant::now();
        }
        let (width, height) = terminal_size();
        terminal.draw(&render_frame(
            &snapshot.render_lines(width, height),
            width,
            height,
            tick,
        ))?;
        tick = tick.wrapping_add(1);

        let Some(byte) = read_byte(FRAME_TIME.as_millis() as i32)? else {
            continue;
        };
        match action(byte) {
            Action::TogglePause => {
                if Config::load()?.paused {
                    control::resume()?;
                } else {
                    control::pause()?;
                }
            }
            Action::Resume => control::resume()?,
            Action::Stop => agent::stop()?,
            Action::EditRepositories => {
                terminal.begin_workspace_editor()?;
                let edited = edit_repositories();
                terminal.resume()?;
                edited?;
            }
            Action::Profile(profile) => control::set_profile(profile)?,
            Action::Quit => break,
            Action::Ignore => {}
        }
        snapshot = Snapshot::read()?;
        refreshed = Instant::now();
    }
    Ok(())
}

fn refresh_queue_routes() {
    let Ok(cfg) = Config::load() else {
        return;
    };
    let workspaces = crate::workspace::WorkspaceIndex::discover(&cfg.search_roots);
    let routes = crate::destination::discover_routes(workspaces.candidates(), &cfg.allow_repos);
    let _ = Spool::open().refresh_routes(&routes);
}

fn edit_repositories() -> Result<()> {
    let mut cfg = Config::load()?;
    let Some(allow_repos) = crate::choose_allow_repos(&cfg)? else {
        return Ok(());
    };
    if allow_repos != cfg.allow_repos {
        cfg.allow_repos = allow_repos;
        cfg.save()?;
        println!("updated included workspaces");
    }
    Ok(())
}

struct DashboardTerminal {
    raw: Option<picker::RawMode>,
}

impl DashboardTerminal {
    fn enter() -> Result<DashboardTerminal> {
        let raw = picker::RawMode::enable()?;
        let mut terminal = DashboardTerminal { raw: Some(raw) };
        terminal.enter_screen()?;
        Ok(terminal)
    }

    fn enter_screen(&mut self) -> Result<()> {
        let mut stderr = std::io::stderr();
        write!(stderr, "\x1b[?1049h{FOREST}{CREAM}\x1b[2J\x1b[H")?;
        stderr.flush()?;
        Ok(())
    }

    fn draw(&mut self, frame: &str) -> Result<()> {
        let mut stderr = std::io::stderr();
        write!(stderr, "\x1b[H{frame}")?;
        stderr.flush()?;
        Ok(())
    }

    fn begin_workspace_editor(&mut self) -> Result<()> {
        if self.raw.is_none() {
            return Ok(());
        }
        let mut stderr = std::io::stderr();
        write!(stderr, "{}", workspace_editor_loading())?;
        stderr.flush()?;
        drop(self.raw.take());
        Ok(())
    }

    fn resume(&mut self) -> Result<()> {
        if self.raw.is_some() {
            return Ok(());
        }
        self.raw = Some(picker::RawMode::enable()?);
        self.enter_screen()
    }
}

/// Keep repository discovery inside the dashboard's alternate screen. Leaving
/// that screen made the terminal snap back to the shell for several seconds,
/// which looked exactly like the dashboard had closed while worktree discovery
/// was still running.
fn workspace_editor_loading() -> String {
    format!(
        "{FOREST}{CREAM}\x1b[2J\x1b[H\r\n  {YELLOW}\x1b[1mKHOTAN OBSERVER\x1b[22m{CREAM}\r\n\r\n  Finding Khotan workspaces…\r\n  {MUTED}Repositories and worktrees are being indexed. This may take a moment.{CREAM}\r\n\r\n"
    )
}

impl Drop for DashboardTerminal {
    fn drop(&mut self) {
        if self.raw.is_some() {
            let mut stderr = std::io::stderr();
            let _ = write!(stderr, "{RESET}\x1b[?1049l");
            let _ = stderr.flush();
        }
        drop(self.raw.take());
    }
}

fn ensure_interactive(interactive: bool) -> Result<()> {
    if !interactive {
        bail!(
            "control needs a terminal; use `status`, `pause`, `resume`, `stop`, or `throttle` from scripts"
        );
    }
    Ok(())
}

fn action(byte: u8) -> Action {
    match byte.to_ascii_lowercase() {
        b'p' => Action::TogglePause,
        b'r' => Action::Resume,
        b's' => Action::Stop,
        b'e' => Action::EditRepositories,
        b'1' => Action::Profile(ThrottleProfile::Gentle),
        b'2' => Action::Profile(ThrottleProfile::Balanced),
        b'3' => Action::Profile(ThrottleProfile::Fast),
        b'q' | 0x03 | 0x04 => Action::Quit,
        _ => Action::Ignore,
    }
}

fn read_byte(timeout_ms: i32) -> Result<Option<u8>> {
    let mut poll = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    let ready = unsafe { libc::poll(&mut poll, 1, timeout_ms) };
    if ready < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    if ready == 0 || poll.revents & libc::POLLIN == 0 {
        return Ok(None);
    }
    let mut byte = [0u8; 1];
    let read = std::io::stdin().read(&mut byte)?;
    Ok((read == 1).then_some(byte[0]))
}

fn terminal_size() -> (usize, usize) {
    unsafe {
        let mut size: libc::winsize = std::mem::zeroed();
        if libc::ioctl(libc::STDERR_FILENO, libc::TIOCGWINSZ, &mut size) == 0
            && size.ws_col > 0
            && size.ws_row > 0
        {
            return (usize::from(size.ws_col), usize::from(size.ws_row));
        }
    }
    (100, 32)
}

fn render_frame(lines: &[UiLine], width: usize, height: usize, tick: u64) -> String {
    let width = width.max(20);
    let height = height.max(10);
    let mut frame = String::with_capacity(width * height * 2);
    frame.push_str(FOREST);
    frame.push_str(CREAM);
    for row in 0..height {
        let line = lines.get(row);
        let text = line.map(|line| fit(&line.text, width)).unwrap_or_default();
        frame.push_str(match line.map(|line| line.tone).unwrap_or(Tone::Plain) {
            Tone::Brand => "\x1b[1m\x1b[38;2;239;226;199m",
            Tone::Accent => "\x1b[1m\x1b[38;2;255;236;136m",
            Tone::Sky => "\x1b[1m\x1b[38;2;185;217;227m",
            Tone::Muted => MUTED,
            Tone::Plain => CREAM,
        });
        frame.push_str(&text);
        frame.push_str("\x1b[22m");
        frame.push_str(&ambient_fill(text.chars().count(), width, row, tick));
        if row + 1 < height {
            frame.push_str("\r\n");
        }
    }
    frame.push_str(RESET);
    frame
}

fn ambient_fill(start: usize, width: usize, row: usize, tick: u64) -> String {
    let mut out = String::with_capacity(width.saturating_sub(start));
    for column in start..width {
        let moving = column
            .wrapping_add((tick as usize).wrapping_mul(2))
            .wrapping_mul(37)
            ^ row.wrapping_mul(67)
            ^ (tick as usize).wrapping_mul(13);
        if moving.is_multiple_of(97) {
            let (color, glyph) = match (column + row + tick as usize) % 3 {
                0 => (YELLOW, '·'),
                1 => (SKY, '✦'),
                _ => (MUTED, '◆'),
            };
            out.push_str(color);
            out.push(glyph);
            out.push_str(CREAM);
        } else {
            out.push(' ');
        }
    }
    out
}

fn push_panel(lines: &mut Vec<UiLine>, inner: usize, rows: &[(String, Tone)]) {
    lines.push(UiLine::new(
        format!("  ╭{}╮", "─".repeat(inner)),
        Tone::Muted,
    ));
    for (body, tone) in rows {
        let body = fit(body, inner);
        lines.push(UiLine::new(format!("  │{}│", pad(&body, inner)), *tone));
    }
    lines.push(UiLine::new(
        format!("  ╰{}╯", "─".repeat(inner)),
        Tone::Muted,
    ));
}

fn workspace_label(entry: &str) -> String {
    Path::new(entry)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| entry.to_string())
}

fn last_activity() -> Option<String> {
    let mut file = File::open(agent::log_file()).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(32 * 1024)))
        .ok()?;
    let mut tail = String::new();
    file.read_to_string(&mut tail).ok()?;
    tail.lines()
        .rev()
        .map(str::trim)
        .find(|line| has_clock_prefix(line))
        .map(ToOwned::to_owned)
}

fn has_clock_prefix(line: &str) -> bool {
    let bytes = line.as_bytes();
    bytes.len() >= 8
        && bytes[0].is_ascii_digit()
        && bytes[1].is_ascii_digit()
        && bytes[2] == b':'
        && bytes[3].is_ascii_digit()
        && bytes[4].is_ascii_digit()
        && bytes[5] == b':'
        && bytes[6].is_ascii_digit()
        && bytes[7].is_ascii_digit()
}

fn fit(value: &str, width: usize) -> String {
    if value.chars().count() <= width {
        return value.to_string();
    }
    if width <= 1 {
        return "…".chars().take(width).collect();
    }
    let mut out: String = value.chars().take(width - 1).collect();
    out.push('…');
    out
}

fn pad(value: &str, width: usize) -> String {
    let len = value.chars().count();
    if len >= width {
        return value.to_string();
    }
    format!("{value}{}", " ".repeat(width - len))
}

fn grouped(value: usize) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(pending: usize) -> Snapshot {
        Snapshot {
            running: true,
            paused: false,
            profile: ThrottleProfile::Gentle,
            tracked: 3725,
            pending,
            routes: vec![RouteState {
                label: "customer".into(),
                pending,
            }],
            allowed: vec!["customer".into(), "another-customer".into()],
            recent: Some("12:34:56 customer (codex) captured 4 uploaded 4".into()),
        }
    }

    fn plain(lines: &[UiLine]) -> String {
        lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn keys_are_single_action_controls() {
        assert_eq!(action(b'p'), Action::TogglePause);
        assert_eq!(action(b'R'), Action::Resume);
        assert_eq!(action(b's'), Action::Stop);
        assert_eq!(action(b'e'), Action::EditRepositories);
        assert_eq!(action(b'1'), Action::Profile(ThrottleProfile::Gentle));
        assert_eq!(action(b'2'), Action::Profile(ThrottleProfile::Balanced));
        assert_eq!(action(b'3'), Action::Profile(ThrottleProfile::Fast));
        assert_eq!(action(b'q'), Action::Quit);
        assert_eq!(action(b'x'), Action::Ignore);
    }

    #[test]
    fn caught_up_dashboard_explains_zero_and_names_workspace_editor() {
        let frame = plain(&snapshot(0).render_lines(100, 36));
        assert!(frame.contains("O B S E R V E R"));
        assert!(frame.contains("CAUGHT UP"));
        assert!(frame.contains("0 records waiting to upload"));
        assert!(frame.contains("INCLUDED WORKSPACES · 2 · [E] EDIT"));
        assert!(frame.contains("RECENT ACTIVITY"));
    }

    #[test]
    fn compact_dashboard_keeps_status_and_controls() {
        let frame = plain(&snapshot(12000).render_lines(60, 20));
        assert!(frame.contains("KHOTAN"));
        assert!(frame.contains("12,000 WAITING"));
        assert!(frame.contains("[P] PAUSE/RESUME"));
        assert!(!frame.contains(WORDMARK[0]));
    }

    #[test]
    fn ambient_frame_moves_without_changing_snapshot_content() {
        let lines = snapshot(0).render_lines(100, 36);
        let first = render_frame(&lines, 100, 36, 0);
        let second = render_frame(&lines, 100, 36, 1);
        assert_ne!(first, second);
        assert!(first.contains("CAUGHT UP"));
        assert!(second.contains("CAUGHT UP"));
    }

    #[test]
    fn non_terminal_dashboard_names_scriptable_alternatives() {
        let error = ensure_interactive(false).unwrap_err().to_string();
        assert!(error.contains("control needs a terminal"));
        assert!(error.contains("pause"));
        assert!(error.contains("throttle"));
    }

    #[test]
    fn workspace_editor_stays_inside_dashboard_screen_while_discovering() {
        let frame = workspace_editor_loading();
        assert!(frame.contains("Finding Khotan workspaces"));
        assert!(frame.contains("worktrees are being indexed"));
        assert!(!frame.contains("\x1b[?1049l"));
    }

    #[test]
    fn activity_requires_a_real_clock_prefix() {
        assert!(has_clock_prefix("12:34:56 customer uploaded 4"));
        assert!(!has_clock_prefix("Watching in 10ms"));
        assert!(!has_clock_prefix("2:34:56 missing leading zero"));
    }
}
