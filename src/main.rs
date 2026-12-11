mod copilot;
mod session;

use std::{
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant, SystemTime},
};

use anyhow::Result;
use chrono::{DateTime, Local, Utc};
use ratatui::{
    DefaultTerminal, Frame,
    crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span, Text},
    widgets::{
        Block, BorderType, Cell, Clear, Paragraph, Row, Scrollbar, ScrollbarOrientation,
        ScrollbarState, Table, TableState, Wrap,
    },
};

use session::{DataDirs, Message, Role, Session, Source, human_size, human_tokens};

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortBy {
    LastActive,
    Size,
    Messages,
    Project,
}

impl SortBy {
    fn next(self) -> Self {
        match self {
            SortBy::LastActive => SortBy::Size,
            SortBy::Size => SortBy::Messages,
            SortBy::Messages => SortBy::Project,
            SortBy::Project => SortBy::LastActive,
        }
    }
    fn label(self) -> &'static str {
        match self {
            SortBy::LastActive => "last active",
            SortBy::Size => "size",
            SortBy::Messages => "messages",
            SortBy::Project => "project",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    List,
    Filter,
    Conversation,
    ConfirmDelete,
    Move,
}

struct App {
    dirs: DataDirs,
    sessions: Vec<Session>,
    /// Indices into `sessions` that pass the filter, in display order.
    visible: Vec<usize>,
    table: TableState,
    filter: String,
    sort: SortBy,
    mode: Mode,
    /// Mode to return to when a dialog is cancelled.
    prev_mode: Mode,
    /// Target folder being typed in the move dialog.
    move_target: String,
    scroll: u16,
    status: Option<String>,
    cache: HashMap<PathBuf, (Option<SystemTime>, Rc<Vec<Message>>)>,
    last_reload: Instant,
    quit: bool,
}

impl App {
    fn new(dirs: DataDirs) -> Result<Self> {
        let mut app = App {
            dirs,
            sessions: Vec::new(),
            visible: Vec::new(),
            table: TableState::default(),
            filter: String::new(),
            sort: SortBy::LastActive,
            mode: Mode::List,
            prev_mode: Mode::List,
            move_target: String::new(),
            scroll: 0,
            status: None,
            cache: HashMap::new(),
            last_reload: Instant::now(),
            quit: false,
        };
        app.reload()?;
        Ok(app)
    }

    fn reload(&mut self) -> Result<()> {
        // Remember the selection by id: indices into `sessions` are invalid after a reload.
        let selected_id = self.selected().map(|s| s.id.clone());
        self.sessions = session::load_all(&self.dirs, &self.sessions)?;
        self.visible.clear();
        self.refresh_view_selecting(selected_id);
        self.last_reload = Instant::now();
        Ok(())
    }

    fn refresh_view(&mut self) {
        let selected_id = self.selected().map(|s| s.id.clone());
        self.refresh_view_selecting(selected_id);
    }

    /// Rebuilds the filtered/sorted view, then selects `selected_id` (or keeps the cursor row).
    fn refresh_view_selecting(&mut self, selected_id: Option<String>) {
        let old_row = self.table.selected().unwrap_or(0);
        let needle = self.filter.to_lowercase();
        self.visible = (0..self.sessions.len())
            .filter(|&i| {
                if needle.is_empty() {
                    return true;
                }
                let s = &self.sessions[i];
                [
                    Some(s.source.name()),
                    Some(s.display_title()),
                    s.first_prompt.as_deref(),
                    Some(&s.project()),
                    Some(&s.id),
                    s.branch.as_deref(),
                    s.model.as_deref(),
                ]
                .into_iter()
                .flatten()
                .any(|f| f.to_lowercase().contains(&needle))
            })
            .collect();
        let ss = &self.sessions;
        match self.sort {
            SortBy::LastActive => self
                .visible
                .sort_by(|&a, &b| ss[b].last_active().cmp(&ss[a].last_active())),
            SortBy::Size => self.visible.sort_by(|&a, &b| ss[b].size.cmp(&ss[a].size)),
            SortBy::Messages => self.visible.sort_by(|&a, &b| {
                (ss[b].user_msgs + ss[b].assistant_msgs)
                    .cmp(&(ss[a].user_msgs + ss[a].assistant_msgs))
            }),
            SortBy::Project => self.visible.sort_by(|&a, &b| {
                ss[a]
                    .project()
                    .cmp(&ss[b].project())
                    .then(ss[b].last_active().cmp(&ss[a].last_active()))
            }),
        }
        let pos = selected_id
            .and_then(|id| self.visible.iter().position(|&i| self.sessions[i].id == id))
            .unwrap_or_else(|| old_row.min(self.visible.len().saturating_sub(1)));
        self.table.select(if self.visible.is_empty() {
            None
        } else {
            Some(pos)
        });
    }

    fn selected(&self) -> Option<&Session> {
        self.table
            .selected()
            .and_then(|i| self.visible.get(i))
            .map(|&i| &self.sessions[i])
    }

    fn messages(&mut self) -> Rc<Vec<Message>> {
        let Some((path, mtime, source)) =
            self.selected().map(|s| (s.path.clone(), s.mtime, s.source))
        else {
            return Rc::new(Vec::new());
        };
        match self.cache.get(&path) {
            Some((m, msgs)) if *m == mtime => msgs.clone(),
            _ => {
                let msgs = Rc::new(session::load_messages(&path, source));
                self.cache.insert(path, (mtime, msgs.clone()));
                msgs
            }
        }
    }

    fn move_by(&mut self, delta: isize) {
        if self.visible.is_empty() {
            return;
        }
        let cur = self.table.selected().unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, self.visible.len() as isize - 1);
        self.table.select(Some(next as usize));
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Press {
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        match self.mode {
            Mode::List => self.key_list(key),
            Mode::Filter => self.key_filter(key),
            Mode::Conversation => self.key_conversation(key),
            Mode::ConfirmDelete => self.key_confirm(key),
            Mode::Move => self.key_move(key),
        }
    }

    fn key_list(&mut self, key: KeyEvent) {
        self.status = None;
        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Esc if !self.filter.is_empty() => {
                self.filter.clear();
                self.refresh_view();
            }
            KeyCode::Esc => self.quit = true,
            KeyCode::Down | KeyCode::Char('j') => self.move_by(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_by(-1),
            KeyCode::PageDown => self.move_by(20),
            KeyCode::PageUp => self.move_by(-20),
            KeyCode::Home | KeyCode::Char('g') => self.move_by(isize::MIN / 2),
            KeyCode::End | KeyCode::Char('G') => self.move_by(isize::MAX / 2),
            KeyCode::Char('/') => self.mode = Mode::Filter,
            KeyCode::Char('s') => {
                self.sort = self.sort.next();
                self.refresh_view();
            }
            KeyCode::Char('r') => match self.reload() {
                Ok(()) => self.status = Some("Reloaded".into()),
                Err(e) => self.status = Some(format!("Reload failed: {e}")),
            },
            KeyCode::Enter | KeyCode::Char('l') if self.selected().is_some() => {
                self.scroll = 0;
                self.mode = Mode::Conversation;
            }
            KeyCode::Char('d') | KeyCode::Delete => self.ask_delete(),
            KeyCode::Char('m') => self.ask_move(),
            _ => {}
        }
    }

    fn ask_delete(&mut self) {
        let Some(s) = self.selected() else { return };
        if s.live {
            self.status = Some(format!(
                "This session is running in {}: it would recreate the file. Exit it first.",
                s.source.app()
            ));
            return;
        }
        self.prev_mode = self.mode;
        self.mode = Mode::ConfirmDelete;
    }

    fn ask_move(&mut self) {
        let Some(s) = self.selected() else { return };
        if s.source == Source::Copilot {
            self.status = Some(format!(
                "Copilot sessions are not tied to a folder: {} works anywhere.",
                s.source.resume_command(&s.id)
            ));
            return;
        }
        if s.live {
            self.status = Some(format!(
                "This session is running in {}. Exit it first.",
                s.source.app()
            ));
            return;
        }
        let Some(cwd) = &s.cwd else {
            self.status = Some("This session has no recorded folder to move from.".into());
            return;
        };
        self.move_target = session::shorten_home(cwd);
        self.prev_mode = self.mode;
        self.mode = Mode::Move;
    }

    fn key_move(&mut self, key: KeyEvent) {
        self.status = None;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Enter => self.do_move(),
            KeyCode::Esc => self.mode = self.prev_mode,
            KeyCode::Backspace => {
                self.move_target.pop();
            }
            KeyCode::Char('u') if ctrl => self.move_target.clear(),
            // Delete the last path component, keeping the slash before it.
            KeyCode::Char('w') if ctrl => {
                let keep = self
                    .move_target
                    .trim_end_matches('/')
                    .rfind('/')
                    .map_or(0, |i| i + 1);
                self.move_target.truncate(keep);
            }
            KeyCode::Char(c) if !ctrl => self.move_target.push(c),
            _ => {}
        }
    }

    fn do_move(&mut self) {
        let Some(s) = self.selected().cloned() else {
            return;
        };
        let folder = match session::move_session(&self.dirs.claude, &s, &self.move_target) {
            Ok(folder) => folder,
            // Stay in the dialog so the path can be corrected.
            Err(e) => {
                self.status = Some(format!("Move failed: {e:#}"));
                return;
            }
        };
        self.mode = Mode::List;
        self.cache.remove(&s.path);
        // Forget the old entry: size and mtime can be unchanged, so a reload might reuse it.
        self.sessions.retain(|x| x.path != s.path);
        self.visible.clear();
        self.status = Some(match self.reload() {
            Ok(()) => format!(
                "Moved to {}. Run there: {}",
                session::shorten_home(&folder),
                s.source.resume_command(&s.id)
            ),
            Err(e) => format!("Moved, but reload failed: {e}"),
        });
        self.refresh_view_selecting(Some(s.id));
    }

    fn key_filter(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => self.mode = Mode::List,
            KeyCode::Esc => {
                self.filter.clear();
                self.mode = Mode::List;
                self.refresh_view();
            }
            KeyCode::Backspace => {
                self.filter.pop();
                self.refresh_view();
            }
            KeyCode::Down => self.move_by(1),
            KeyCode::Up => self.move_by(-1),
            KeyCode::Char(c) => {
                self.filter.push(c);
                self.refresh_view();
            }
            _ => {}
        }
    }

    fn key_conversation(&mut self, key: KeyEvent) {
        self.status = None;
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('h') | KeyCode::Left => {
                self.mode = Mode::List
            }
            KeyCode::Down | KeyCode::Char('j') => self.scroll = self.scroll.saturating_add(1),
            KeyCode::Up | KeyCode::Char('k') => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll = self.scroll.saturating_add(20),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(20),
            KeyCode::Home | KeyCode::Char('g') => self.scroll = 0,
            KeyCode::End | KeyCode::Char('G') => self.scroll = u16::MAX,
            KeyCode::Char('n') => {
                self.move_by(1);
                self.scroll = 0;
            }
            KeyCode::Char('p') => {
                self.move_by(-1);
                self.scroll = 0;
            }
            KeyCode::Char('d') | KeyCode::Delete => self.ask_delete(),
            KeyCode::Char('m') => self.ask_move(),
            _ => {}
        }
    }

    fn key_confirm(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                self.mode = Mode::List;
                let Some(s) = self.selected().cloned() else {
                    return;
                };
                match session::delete_session(&self.dirs, &s) {
                    Ok(n) => {
                        self.cache.remove(&s.path);
                        self.sessions.retain(|x| x.path != s.path);
                        // `visible` holds indices into the old `sessions`; drop it before
                        // rebuilding so nothing looks up a stale index.
                        self.visible.clear();
                        self.refresh_view_selecting(None);
                        self.status = Some(format!(
                            "Deleted \"{}\" ({}, {n} path{})",
                            s.display_title(),
                            human_size(s.size),
                            if n == 1 { "" } else { "s" }
                        ));
                    }
                    Err(e) => self.status = Some(format!("Delete failed: {e}")),
                }
            }
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Char('q') => {
                self.mode = self.prev_mode
            }
            _ => {}
        }
    }
}

fn fmt_time(t: Option<DateTime<Utc>>) -> String {
    t.map(|t| t.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "—".into())
}

fn fmt_ago(t: Option<DateTime<Utc>>) -> String {
    let Some(t) = t else { return "—".into() };
    let d = Utc::now().signed_duration_since(t);
    if d.num_minutes() < 1 {
        "just now".into()
    } else if d.num_hours() < 1 {
        format!("{}m ago", d.num_minutes())
    } else if d.num_days() < 1 {
        format!("{}h ago", d.num_hours())
    } else if d.num_days() < 30 {
        format!("{}d ago", d.num_days())
    } else {
        t.with_timezone(&Local).format("%Y-%m-%d").to_string()
    }
}

fn fmt_duration(s: &Session) -> String {
    match (s.start, s.end) {
        (Some(a), Some(b)) => {
            let m = (b - a).num_minutes();
            if m < 60 {
                format!("{m}m")
            } else {
                format!("{}h {:02}m", m / 60, m % 60)
            }
        }
        _ => "—".into(),
    }
}

const ACCENT: Color = Color::Rgb(217, 119, 87);
const COPILOT: Color = Color::Rgb(160, 120, 230);

fn source_color(s: Source) -> Color {
    match s {
        Source::Claude => ACCENT,
        Source::Copilot => COPILOT,
    }
}

fn draw(f: &mut Frame, app: &mut App) {
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(f.area());

    draw_header(f, app, header);
    let base = match app.mode {
        Mode::ConfirmDelete | Mode::Move => app.prev_mode,
        m => m,
    };
    match base {
        Mode::Conversation => draw_conversation(f, app, body),
        _ => {
            let [list, detail] = if body.width >= 120 {
                Layout::horizontal([Constraint::Percentage(60), Constraint::Percentage(40)])
                    .areas(body)
            } else {
                Layout::vertical([Constraint::Percentage(60), Constraint::Percentage(40)])
                    .areas(body)
            };
            draw_table(f, app, list);
            draw_detail(f, app, detail);
        }
    }
    draw_footer(f, app, footer);

    match app.mode {
        Mode::ConfirmDelete => draw_confirm(f, app),
        Mode::Move => draw_move(f, app),
        _ => {}
    }
}

fn draw_header(f: &mut Frame, app: &App, area: Rect) {
    let total: u64 = app.sessions.iter().map(|s| s.size).sum();
    let shown: u64 = app.visible.iter().map(|&i| app.sessions[i].size).sum();
    let mut spans = vec![
        " agent sessions ".bold().fg(Color::Black).bg(ACCENT),
        format!(
            "  {} / {} sessions · {} / {} · sorted by {}",
            app.visible.len(),
            app.sessions.len(),
            human_size(shown),
            human_size(total),
            app.sort.label()
        )
        .into(),
    ];
    if !app.filter.is_empty() || app.mode == Mode::Filter {
        spans.push("  filter: ".dim());
        spans.push(Span::styled(
            app.filter.clone(),
            Style::new().fg(ACCENT).bold(),
        ));
        if app.mode == Mode::Filter {
            spans.push("▏".fg(ACCENT));
        }
    }
    f.render_widget(Line::from(spans), area);
}

fn draw_table(f: &mut Frame, app: &mut App, area: Rect) {
    let rows: Vec<Row> = app
        .visible
        .iter()
        .map(|&i| {
            let s = &app.sessions[i];
            Row::new(vec![
                if s.live {
                    Cell::from("● live").style(Style::new().fg(Color::Green).bold())
                } else {
                    Cell::from(fmt_ago(s.last_active())).style(Style::new().fg(Color::Gray))
                },
                Cell::from(s.source.name()).style(Style::new().fg(source_color(s.source))),
                Cell::from(s.project()).style(Style::new().fg(Color::Cyan)),
                Cell::from(s.display_title().to_string()),
                Cell::from(format!("{:>4}", s.user_msgs + s.assistant_msgs))
                    .style(Style::new().fg(Color::Gray)),
                Cell::from(format!("{:>7}", human_size(s.size)))
                    .style(Style::new().fg(Color::Yellow)),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(10),
            Constraint::Length(7),
            Constraint::Percentage(30),
            Constraint::Fill(1),
            Constraint::Length(4),
            Constraint::Length(7),
        ],
    )
    .header(
        Row::new(["Active", "Agent", "Project", "Title", "Msgs", "Size"])
            .style(Style::new().bold().fg(ACCENT)),
    )
    .row_highlight_style(
        Style::new()
            .bg(Color::Rgb(60, 60, 70))
            .add_modifier(Modifier::BOLD),
    )
    .highlight_symbol("▶ ")
    .block(
        Block::bordered()
            .border_type(BorderType::Rounded)
            .title(" Sessions "),
    );
    f.render_stateful_widget(table, area, &mut app.table);

    let mut sb = ScrollbarState::new(app.visible.len()).position(app.table.selected().unwrap_or(0));
    f.render_stateful_widget(
        Scrollbar::new(ScrollbarOrientation::VerticalRight),
        area.inner(ratatui::layout::Margin {
            vertical: 1,
            horizontal: 0,
        }),
        &mut sb,
    );
}

fn kv(k: &str, v: String) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{k:>9} "), Style::new().fg(Color::DarkGray)),
        Span::raw(v),
    ])
}

fn draw_detail(f: &mut Frame, app: &mut App, area: Rect) {
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title(" Details ");
    let Some(s) = app.selected().cloned() else {
        f.render_widget(Paragraph::new("No sessions match.").block(block), area);
        return;
    };
    let mut lines = vec![
        Line::from(s.display_title().to_string()).bold().fg(ACCENT),
        Line::raw(""),
        kv("agent", s.source.app().to_string()),
        kv("id", s.id.clone()),
        kv("project", s.project()),
        kv("branch", s.branch.clone().unwrap_or_else(|| "—".into())),
        kv("model", s.model.clone().unwrap_or_else(|| "—".into())),
        kv("started", fmt_time(s.start)),
        kv(
            "last",
            format!("{} ({})", fmt_time(s.end), fmt_duration(&s)),
        ),
        kv(
            "messages",
            format!("{} user · {} assistant", s.user_msgs, s.assistant_msgs),
        ),
        kv(
            "tokens",
            format!(
                "{} in · {} out",
                human_tokens(s.input_tokens),
                human_tokens(s.output_tokens)
            ),
        ),
        kv("size", human_size(s.size)),
        kv("version", s.version.clone().unwrap_or_else(|| "—".into())),
        kv("resume", s.source.resume_command(&s.id)),
        Line::raw(""),
        Line::from("Recent prompts").bold().underlined(),
    ];
    let msgs = app.messages();
    let prompts: Vec<&Message> = msgs.iter().filter(|m| m.role == Role::User).collect();
    for m in prompts.iter().rev().take(8).rev() {
        let text: String = m.text.split_whitespace().collect::<Vec<_>>().join(" ");
        lines.push(Line::from(vec![
            Span::styled("› ", Style::new().fg(ACCENT)),
            Span::raw(text),
        ]));
    }
    f.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(block),
        area,
    );
}

fn draw_conversation(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(s) = app.selected().cloned() else {
        return;
    };
    let msgs = app.messages();
    let mut text = Text::default();
    for m in msgs.iter() {
        let (label, style) = match m.role {
            Role::User => ("You", Style::new().fg(Color::Green).bold()),
            Role::Assistant => match s.source {
                Source::Claude => ("Claude", Style::new().fg(ACCENT).bold()),
                Source::Copilot => ("Copilot", Style::new().fg(COPILOT).bold()),
            },
            Role::Tool => ("", Style::new().fg(Color::DarkGray)),
        };
        if m.role == Role::Tool {
            text.push_line(Line::styled(m.text.clone(), style));
            continue;
        }
        text.push_line(Line::raw(""));
        text.push_line(Line::from(vec![
            Span::styled(label, style),
            Span::styled(
                format!("  {}", fmt_time(m.timestamp)),
                Style::new().fg(Color::DarkGray),
            ),
        ]));
        for l in m.text.lines() {
            text.push_line(Line::raw(l.to_string()));
        }
    }

    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title(format!(" {} ", s.display_title()))
        .title_bottom(Line::from(format!(" {} · {} ", s.project(), s.id)).right_aligned());
    let para = Paragraph::new(text).wrap(Wrap { trim: false });
    let inner_h = area.height.saturating_sub(2);
    let total = para.line_count(area.width.saturating_sub(2)) as u16;
    let max_scroll = total.saturating_sub(inner_h);
    app.scroll = app.scroll.min(max_scroll);
    f.render_widget(para.block(block).scroll((app.scroll, 0)), area);

    let mut sb = ScrollbarState::new(max_scroll as usize).position(app.scroll as usize);
    f.render_stateful_widget(
        Scrollbar::new(ScrollbarOrientation::VerticalRight),
        area.inner(ratatui::layout::Margin {
            vertical: 1,
            horizontal: 0,
        }),
        &mut sb,
    );
}

fn draw_footer(f: &mut Frame, app: &App, area: Rect) {
    if let Some(st) = &app.status {
        f.render_widget(Line::from(format!(" {st}")).fg(Color::Yellow), area);
        return;
    }
    let keys: &[(&str, &str)] = match app.mode {
        Mode::ConfirmDelete => &[("enter", "delete"), ("esc", "cancel")],
        Mode::Move => &[
            ("type", "new folder"),
            ("ctrl-w", "delete last part"),
            ("ctrl-u", "clear"),
            ("enter", "move"),
            ("esc", "cancel"),
        ],
        Mode::List => &[
            ("↑↓/jk", "move"),
            ("enter", "open"),
            ("/", "filter"),
            ("s", "sort"),
            ("d", "delete"),
            ("m", "move"),
            ("r", "reload"),
            ("q", "quit"),
        ],
        Mode::Filter => &[("type", "filter"), ("enter", "apply"), ("esc", "clear")],
        Mode::Conversation => &[
            ("↑↓/jk", "scroll"),
            ("d", "delete"),
            ("m", "move"),
            ("pgup/pgdn", "page"),
            ("g/G", "top/bottom"),
            ("n/p", "next/prev session"),
            ("esc", "back"),
        ],
    };
    let mut spans = Vec::new();
    for (k, d) in keys {
        spans.push(Span::styled(
            format!(" {k} "),
            Style::new().fg(ACCENT).bold(),
        ));
        spans.push(Span::styled(format!("{d}  "), Style::new().fg(Color::Gray)));
    }
    f.render_widget(Line::from(spans), area);
}

fn popup_area(area: Rect, w: u16, h: u16) -> Rect {
    let (w, h) = (w.min(area.width), h.min(area.height));
    Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    )
}

fn draw_move(f: &mut Frame, app: &App) {
    let Some(s) = app.selected() else { return };
    let popup = popup_area(f.area(), 90, 9);
    f.render_widget(Clear, popup);
    // Keep the end of a long path, where the typing happens, in view.
    let room = popup.width.saturating_sub(6) as usize;
    let skip = app.move_target.chars().count().saturating_sub(room);
    let input: String = app.move_target.chars().skip(skip).collect();
    let text = vec![
        Line::from(s.display_title().to_string()).fg(ACCENT),
        Line::from(format!("from {}", s.project())).dim(),
        Line::raw(""),
        Line::from(vec!["› ".fg(ACCENT), input.bold(), "▏".fg(ACCENT)]),
        Line::raw(""),
        Line::from("The folder must already exist. Only the session moves, not your files.").dim(),
    ];
    f.render_widget(
        Paragraph::new(text).block(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(Style::new().fg(ACCENT))
                .title(" Move session to folder "),
        ),
        popup,
    );
}

fn draw_confirm(f: &mut Frame, app: &App) {
    let Some(s) = app.selected() else { return };
    let popup = popup_area(f.area(), 64, 8);
    f.render_widget(Clear, popup);
    let text = vec![
        Line::from("Delete this session permanently?").bold(),
        Line::raw(""),
        Line::from(s.display_title().to_string()).fg(ACCENT),
        Line::from(format!("{} · {}", s.project(), human_size(s.size))).dim(),
        Line::raw(""),
        Line::from(vec![
            " enter ".bold().fg(Color::Black).bg(Color::Red),
            " delete    ".into(),
            " esc ".bold().fg(Color::Black).bg(Color::Gray),
            " cancel".into(),
        ]),
    ];
    f.render_widget(
        Paragraph::new(text).wrap(Wrap { trim: true }).block(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(Style::new().fg(Color::Red))
                .title(" Confirm "),
        ),
        popup,
    );
}

fn run(term: &mut DefaultTerminal, mut app: App) -> Result<()> {
    while !app.quit {
        // Pick up sessions created, changed or deleted outside the app (only changed files are re-parsed).
        if !matches!(app.mode, Mode::ConfirmDelete | Mode::Move)
            && app.last_reload.elapsed() >= Duration::from_secs(3)
            && let Err(e) = app.reload()
        {
            app.status = Some(format!("Reload failed: {e}"));
        }
        term.draw(|f| draw(f, &mut app))?;
        if event::poll(Duration::from_millis(250))?
            && let Event::Key(key) = event::read()?
        {
            app.handle_key(key);
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let app = App::new(DataDirs::from_env())
        .map_err(|e| anyhow::anyhow!("failed to read sessions: {e}"))?;
    let mut term = ratatui::init();
    let res = run(&mut term, app);
    ratatui::restore();
    res
}
