use std::io::stdout;
use std::path::Path;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::stream;

use ratatui::crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
    KeyboardEnhancementFlags, MouseButton, MouseEvent, MouseEventKind, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::{event, execute};
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Wrap};
use ratatui::{DefaultTerminal, Frame};

const TICK_RATE: Duration = Duration::from_millis(500);
/// Text rows inside the conversation list, the prompt, and the path list.
const BOX_LINES: u16 = 6;
/// Outer height of those boxes, including the border.
const BOX_HEIGHT: u16 = BOX_LINES + 2;

const VOID: Color = Color::Rgb(4, 8, 18);
const INK: Color = Color::Rgb(186, 230, 253);
const CYAN: Color = Color::Rgb(34, 211, 238);
const CYAN_DIM: Color = Color::Rgb(14, 78, 110);
const MAGENTA: Color = Color::Rgb(192, 132, 252);
const HUD: Color = Color::Rgb(125, 166, 196);

pub fn main(config: Config) -> std::io::Result<()> {
    let mut terminal = ratatui::init();
    // Ask the terminal to tell Ctrl+M apart from Enter. Many terminals still send both as Enter.
    let _ = execute!(
        stdout(),
        EnableMouseCapture,
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES),
    );

    let app_result = App::new(config).run(&mut terminal);

    let _ = execute!(stdout(), PopKeyboardEnhancementFlags, DisableMouseCapture);
    ratatui::restore();
    app_result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    Conversations,
    Chat,
    Prompt,
    Image,
    Paths,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    You,
    Ai,
}

struct Picture {
    id: u32,
    path: String,
    description: String,
    width: u16,
    height: u16,
    pixels: Option<image::RgbaImage>,
    preview_tried: bool,
    scaled_key: Option<(u32, u32)>,
    scaled: Option<image::RgbaImage>,
}

struct Message {
    role: Role,
    /// Text placed in the next API request. The chat pane shows a derived view.
    content: String,
    /// Label in the chat header. Assistant turns keep the model name from send time.
    speaker: String,
    sent_at: String,
}

struct Conversation {
    id: u32,
    title: String,
    messages: Vec<Message>,
    input: String,
    cursor: usize,
    chat_scroll: u16,
    stick: bool,
    pictures: Vec<Picture>,
    selected: Option<u32>,
    path_scroll: u16,
}

impl Conversation {
    fn new(id: u32) -> Self {
        Self {
            id,
            title: "New chat".to_string(),
            messages: Vec::new(),
            input: String::new(),
            cursor: 0,
            chat_scroll: 0,
            stick: false,
            pictures: Vec::new(),
            selected: None,
            path_scroll: 0,
        }
    }
}

struct Hits {
    conversations: Rect,
    conversation_rows: Vec<(u32, Rect)>,
    chat: Rect,
    prompt: Rect,
    image: Rect,
    thumbnail: Rect,
    paths: Rect,
    rows: Vec<(u32, Rect)>,
    model_rows: Vec<(usize, Rect)>,
}

impl Default for Hits {
    fn default() -> Self {
        Self {
            conversations: Rect::default(),
            conversation_rows: Vec::new(),
            chat: Rect::default(),
            prompt: Rect::default(),
            image: Rect::default(),
            thumbnail: Rect::default(),
            paths: Rect::default(),
            rows: Vec::new(),
            model_rows: Vec::new(),
        }
    }
}

struct ChatStream {
    rx: Receiver<stream::StreamMsg>,
    conversation: usize,
    message: usize,
}

struct App {
    running: bool,
    focus: Focus,
    full: bool,
    conversations: Vec<Conversation>,
    active: usize,
    next_conversation: u32,
    conv_scroll: u16,
    cursor_on: bool,
    config: Config,
    /// When false, Enter stores the prompt and does not call the server.
    live: bool,
    models: Vec<stream::RemoteModel>,
    model_index: usize,
    models_open: bool,
    model_scroll: u16,
    model_error: Option<String>,
    models_rx: Option<Receiver<Result<Vec<stream::RemoteModel>, String>>>,
    chat: Option<ChatStream>,
    hits: Hits,
    notice: Option<String>,
}

impl App {
    fn new(config: Config) -> Self {
        let live = !config.offline;
        let preferred = config.model.clone();
        let mut app = Self {
            running: true,
            focus: Focus::Prompt,
            full: false,
            conversations: vec![Conversation::new(1)],
            active: 0,
            next_conversation: 2,
            conv_scroll: 0,
            cursor_on: true,
            config,
            live,
            models: Vec::new(),
            model_index: 0,
            models_open: false,
            model_scroll: 0,
            model_error: None,
            models_rx: None,
            chat: None,
            hits: Hits::default(),
            notice: None,
        };
        if let Some(model) = preferred {
            app.models = vec![stream::RemoteModel {
                id: model.clone(),
                name: model,
            }];
        }
        if app.config.roots.is_empty() {
            app.notice = Some("Set --root to preview and open photos.".to_string());
        }
        app
    }

    fn with_root(root: impl Into<String>) -> Self {
        let root = root.into();
        Self::new(Config {
            api_base: Config::default_api().into(),
            roots: vec![Path::new(&root).to_path_buf()],
            model: None,
            offline: false,
        })
    }

    fn run(&mut self, terminal: &mut DefaultTerminal) -> std::io::Result<()> {
        self.refresh_models();
        let mut last_tick = Instant::now();
        while self.running {
            self.drain();
            terminal.draw(|frame| self.render(frame))?;
            let timeout = if self.chat.is_some() {
                Duration::from_millis(30)
            } else {
                TICK_RATE.saturating_sub(last_tick.elapsed())
            };
            if event::poll(timeout)? {
                match event::read()? {
                    Event::Key(key) => self.handle_key(key),
                    Event::Mouse(mouse) => self.handle_mouse(mouse),
                    _ => {}
                }
            }
            if last_tick.elapsed() >= TICK_RATE {
                self.on_tick();
                last_tick = Instant::now();
            }
        }
        Ok(())
    }

    fn render(&mut self, frame: &mut Frame) {
        self.hits = Hits::default();
        frame.render_widget(Block::default().style(hud()), frame.area());

        let shell = Block::bordered()
            .border_style(Style::new().fg(CYAN))
            .style(hud())
            .title(Span::styled(" PHOTAO ", Style::new().fg(CYAN).bold()))
            .title(self.status_line())
            .title_bottom(self.help_line());
        let body = shell.inner(frame.area());
        frame.render_widget(shell, frame.area());
        if body.width == 0 || body.height == 0 {
            return;
        }

        // Chat and the image view split the width in half. The prompt and the
        // path list share the same height along the bottom.
        if self.full {
            let [image, thumbnail, paths] = Layout::vertical([
                Constraint::Length(BOX_HEIGHT),
                Constraint::Fill(1),
                Constraint::Length(BOX_HEIGHT),
            ])
            .areas(body);
            self.render_image(frame, image);
            self.render_thumbnail(frame, thumbnail);
            self.render_paths(frame, paths);
        } else {
            let [left, right] =
                Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
                    .areas(body);
            let [conversations, chat, prompt] = Layout::vertical([
                Constraint::Length(BOX_HEIGHT),
                Constraint::Fill(1),
                Constraint::Length(BOX_HEIGHT),
            ])
            .areas(left);
            let [image, thumbnail, paths] = Layout::vertical([
                Constraint::Length(BOX_HEIGHT),
                Constraint::Fill(1),
                Constraint::Length(BOX_HEIGHT),
            ])
            .areas(right);
            self.render_conversations(frame, conversations);
            self.render_chat(frame, chat);
            self.render_prompt(frame, prompt);
            self.render_image(frame, image);
            self.render_thumbnail(frame, thumbnail);
            self.render_paths(frame, paths);
        }
        if self.models_open {
            self.render_model_picker(frame, body);
        }
    }

    fn render_model_picker(&mut self, frame: &mut Frame, area: Rect) {
        let rows = self.models.len().max(1) as u16;
        let height = (rows + 2).clamp(4, area.height.max(4));
        let width = area.width.min(52).max(24);
        let rect = Rect {
            x: area.x + area.width.saturating_sub(width) / 2,
            y: area.y + area.height.saturating_sub(height) / 2,
            width,
            height,
        };
        let block = panel("Models", true).title(Line::from(" Enter ").right_aligned());
        let inner = block.inner(rect);
        frame.render_widget(Block::default().style(hud()), rect);
        frame.render_widget(block, rect);
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        if self.models.is_empty() {
            let message = self
                .model_error
                .clone()
                .unwrap_or_else(|| "Loading models…".to_string());
            frame.render_widget(
                Paragraph::new(message)
                    .style(Style::new().fg(HUD).bg(VOID))
                    .wrap(Wrap { trim: false }),
                inner,
            );
            return;
        }

        let height = inner.height as usize;
        let mut scroll = self.model_scroll as usize;
        if self.model_index < scroll {
            scroll = self.model_index;
        } else if self.model_index >= scroll + height {
            scroll = self.model_index + 1 - height;
        }
        self.model_scroll = scroll as u16;
        let width = inner.width as usize;
        for row in 0..height {
            let Some(model) = self.models.get(scroll + row) else {
                break;
            };
            let selected = scroll + row == self.model_index;
            let style = if selected {
                Style::new().fg(VOID).bg(CYAN).bold()
            } else {
                hud()
            };
            let marker = if selected { ">" } else { " " };
            let label = if model.name != model.id {
                format!(
                    "{marker} [{}] {}  {}",
                    row + scroll + 1,
                    model.id,
                    model.name
                )
            } else {
                format!("{marker} [{}] {}", row + scroll + 1, model.id)
            };
            let text = fit_end(&label, width);
            let padded = format!("{text:<width$}");
            let row_rect = Rect {
                x: inner.x,
                y: inner.y + row as u16,
                width: inner.width,
                height: 1,
            };
            frame.render_widget(Paragraph::new(Span::styled(padded, style)), row_rect);
            self.hits.model_rows.push((scroll + row, row_rect));
        }
    }

    fn status_line(&self) -> Line<'static> {
        let model = self.model_label();
        let (mark, color) = if self.model_error.is_some() {
            ("● OFFLINE ", MAGENTA)
        } else if self.models.is_empty() {
            ("● … ", HUD)
        } else {
            ("● LIVE ", CYAN)
        };
        let mut spans = vec![
            Span::styled(format!(" [Model: {model}] "), Style::new().fg(HUD)),
            Span::styled(mark, Style::new().fg(color).bold()),
        ];
        if let Some(notice) = &self.notice {
            spans.push(Span::styled(
                format!(" {notice} "),
                Style::new().fg(MAGENTA),
            ));
        }
        Line::from(spans).right_aligned()
    }

    fn help_line(&self) -> Line<'static> {
        Line::from(Span::styled(
            " Tab: Focus │ Ctrl+G: Model │ Ctrl+N: New │ ↑↓: Select │ Enter: Send/Open │ Ctrl+O: Open │ Shift+Enter: New line │ Ctrl+C: Quit ",
            Style::new().fg(HUD),
        ))
        .centered()
    }

    fn render_conversations(&mut self, frame: &mut Frame, area: Rect) {
        let focused = self.focus == Focus::Conversations;
        let block = panel("Conversations", focused).title(Line::from(" Ctrl+N ").right_aligned());
        let inner = block.inner(area);
        frame.render_widget(block, area);
        self.hits.conversations = area;
        if inner.width == 0 || inner.height == 0 {
            return;
        }

        let height = inner.height as usize;
        let mut scroll = self.conv_scroll as usize;
        if self.active < scroll {
            scroll = self.active;
        } else if self.active >= scroll + height {
            scroll = self.active + 1 - height;
        }
        self.conv_scroll = scroll as u16;

        let width = inner.width as usize;
        for row in 0..height {
            let Some(conversation) = self.conversations.get(scroll + row) else {
                break;
            };
            let selected = scroll + row == self.active;
            let style = if selected {
                Style::new().fg(VOID).bg(CYAN).bold()
            } else {
                hud()
            };
            let marker = if selected { ">" } else { " " };
            let text = fit_end(
                &format!("{marker} [{}] {}", conversation.id, conversation.title),
                width,
            );
            let padded = format!("{text:<width$}");
            let rect = Rect {
                x: inner.x,
                y: inner.y + row as u16,
                width: inner.width,
                height: 1,
            };
            frame.render_widget(Paragraph::new(Span::styled(padded, style)), rect);
            self.hits.conversation_rows.push((conversation.id, rect));
        }
    }

    fn render_chat(&mut self, frame: &mut Frame, area: Rect) {
        let block = panel("Chat History", self.focus == Focus::Chat);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        self.hits.chat = area;
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        if self.active().messages.is_empty() {
            frame.render_widget(
                Paragraph::new(
                    "Enter sends to the selected model. Ctrl+G lists models from the server.",
                )
                .style(Style::new().fg(HUD).bg(VOID))
                .wrap(Wrap { trim: false }),
                inner,
            );
            return;
        }

        let lines = self.chat_lines(inner.width as usize);
        let total = lines.len() as u16;
        let max_scroll = total.saturating_sub(inner.height);
        let conversation = self.active_mut();
        if conversation.stick || conversation.chat_scroll >= max_scroll {
            conversation.chat_scroll = max_scroll;
            conversation.stick = true;
        }
        let shown: Vec<_> = lines
            .into_iter()
            .skip(conversation.chat_scroll as usize)
            .take(inner.height as usize)
            .collect();
        frame.render_widget(Paragraph::new(shown).style(hud()), inner);
    }

    fn chat_lines(&self, width: usize) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        for (index, message) in self.active().messages.iter().enumerate() {
            lines.extend(wrap_message(message, width));
            if index + 1 != self.active().messages.len() {
                lines.push(Line::from(""));
            }
        }
        lines
    }

    fn render_prompt(&mut self, frame: &mut Frame, area: Rect) {
        let block = panel("Prompt Input", self.focus == Focus::Prompt)
            .title(Line::from(" Shift+Enter ").right_aligned());
        let inner = block.inner(area);
        frame.render_widget(block, area);
        self.hits.prompt = area;
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let (lines, cursor_row, cursor_col) = self.prompt_text();
        let scroll_y = cursor_row.saturating_sub(inner.height.saturating_sub(1));
        let scroll_x = cursor_col.saturating_sub(inner.width.saturating_sub(1));
        frame.render_widget(
            Paragraph::new(lines)
                .style(hud())
                .scroll((scroll_y, scroll_x)),
            inner,
        );
    }

    fn prompt_text(&self) -> (Vec<Line<'static>>, u16, u16) {
        let input = self.active().input.clone();
        let cursor = self.active().cursor.min(input.chars().count());
        let (row, col) = cursor_position(&input, cursor);
        let show_cursor = self.focus == Focus::Prompt && self.cursor_on;
        let mut lines = Vec::new();
        for (index, line) in input.split('\n').enumerate() {
            let prefix = if index == 0 { ">> " } else { "" };
            if show_cursor && index == row {
                lines.push(prompt_cursor_line(line, col, prefix));
            } else {
                lines.push(Line::from(format!("{prefix}{line}")));
            }
        }
        let prefix_cols = if row == 0 { 3 } else { 0 };
        (lines, row as u16, (prefix_cols + col) as u16)
    }

    fn render_image(&mut self, frame: &mut Frame, area: Rect) {
        let title = if self.full {
            "Image View — Full"
        } else {
            "Image View"
        };
        let focused = self.focus == Focus::Image;
        let block = panel(title, focused).title(Line::from(" Ctrl+F ").right_aligned());
        let inner = block.inner(area);
        frame.render_widget(block, area);
        self.hits.image = area;
        if inner.width == 0 || inner.height == 0 {
            return;
        }

        let picture = self.selected_picture().map(|picture| PictureView {
            id: picture.id,
            path: picture.path.clone(),
            description: picture.description.clone(),
            width: picture.width,
            height: picture.height,
        });
        let header = match &picture {
            Some(picture) => format!(
                "File: [{}] {}\nSize: {} | Zoom: Fit\nDescription: {}",
                picture.id,
                picture.path,
                size_label(picture.width, picture.height),
                picture.description
            ),
            None => "File: —\nSize: — | Zoom: Fit\nDescription: —".to_string(),
        };
        frame.render_widget(
            Paragraph::new(header)
                .style(hud())
                .wrap(Wrap { trim: false }),
            inner,
        );
    }

    fn render_thumbnail(&mut self, frame: &mut Frame, area: Rect) {
        let focused = self.focus == Focus::Image;
        let block = panel("Thumbnail", focused);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        self.hits.thumbnail = area;
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        self.ensure_preview();
        let pixel_rows = u32::from(inner.height) * 2;
        let source = self.selected_picture().and_then(|picture| {
            picture.pixels.as_ref().map(|image| {
                fitted_size(
                    image.width(),
                    image.height(),
                    u32::from(inner.width),
                    pixel_rows,
                )
            })
        });
        if let Some((cols, rows)) = source.filter(|(cols, rows)| *cols > 0 && *rows > 0) {
            if let Some(pixels) = self.scaled_thumbnail(cols, rows) {
                paint_image(frame, inner, &pixels);
                return;
            }
        }
        let message = if self.selected_picture().is_some() {
            "No preview for this file."
        } else {
            "No image selected."
        };
        frame.render_widget(
            Paragraph::new(message)
                .style(Style::new().fg(HUD).bg(VOID))
                .centered(),
            inner,
        );
    }

    fn render_paths(&mut self, frame: &mut Frame, area: Rect) {
        let focused = self.focus == Focus::Paths;
        let root_label = self.config.display_root();
        let block = panel("Candidates", focused)
            .title(Line::from(format!(" {root_label} ")).right_aligned());
        let inner = block.inner(area);
        frame.render_widget(block, area);
        self.hits.paths = area;
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        if self.active().pictures.is_empty() {
            let empty = if self.config.roots.is_empty() {
                "Set --root, then ask in natural language.".to_string()
            } else {
                "No candidates yet — describe the photo you want.".to_string()
            };
            frame.render_widget(
                Paragraph::new(empty).style(Style::new().fg(HUD).bg(VOID)),
                inner,
            );
            return;
        }

        let selected_index = {
            let conversation = self.active();
            conversation
                .selected
                .and_then(|id| {
                    conversation
                        .pictures
                        .iter()
                        .position(|picture| picture.id == id)
                })
                .unwrap_or(0)
        };
        let height = inner.height as usize;
        let mut scroll = self.active().path_scroll as usize;
        if selected_index < scroll {
            scroll = selected_index;
        } else if selected_index >= scroll + height {
            scroll = selected_index + 1 - height;
        }
        self.active_mut().path_scroll = scroll as u16;

        let width = inner.width as usize;
        let selected_id = self.active().selected;
        let visible: Vec<(u32, String)> = self
            .active()
            .pictures
            .iter()
            .skip(scroll)
            .take(height)
            .map(|picture| (picture.id, picture.path.clone()))
            .collect();
        for (row, (id, path)) in visible.into_iter().enumerate() {
            let selected = selected_id == Some(id);
            let style = if selected {
                Style::new().fg(VOID).bg(CYAN).bold()
            } else {
                hud()
            };
            let marker = if selected { ">" } else { " " };
            let text = fit_end(&format!("{marker} [{id}] {path}"), width);
            let padded = format!("{text:<width$}");
            let rect = Rect {
                x: inner.x,
                y: inner.y + row as u16,
                width: inner.width,
                height: 1,
            };
            frame.render_widget(Paragraph::new(Span::styled(padded, style)), rect);
            self.hits.rows.push((id, rect));
        }
    }

    fn selected_picture(&self) -> Option<&Picture> {
        let conversation = self.active();
        let id = conversation.selected?;
        conversation
            .pictures
            .iter()
            .find(|picture| picture.id == id)
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            return;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c') if ctrl => self.running = false,
            KeyCode::Char('n') if ctrl => self.new_conversation(),
            KeyCode::Char('m' | 'g') if ctrl => self.open_models(),
            KeyCode::Char('o') if ctrl => self.open_selected(),
            KeyCode::Char('j') if ctrl && self.focus == Focus::Prompt => self.insert_char('\n'),
            KeyCode::Enter if self.models_open => self.models_open = false,
            KeyCode::Enter
                if self.focus == Focus::Prompt
                    && (key.modifiers.contains(KeyModifiers::SHIFT)
                        || key.modifiers.contains(KeyModifiers::ALT)) =>
            {
                self.insert_char('\n');
            }
            KeyCode::Enter if matches!(self.focus, Focus::Paths | Focus::Image) => {
                self.open_selected();
            }
            KeyCode::Enter if self.focus == Focus::Prompt => self.submit(),
            KeyCode::Char('f') if ctrl => {
                self.full = !self.full;
                if self.full
                    && matches!(
                        self.focus,
                        Focus::Conversations | Focus::Chat | Focus::Prompt
                    )
                {
                    self.focus = Focus::Image;
                }
            }
            KeyCode::Tab => self.cycle_focus(true),
            KeyCode::BackTab => self.cycle_focus(false),
            KeyCode::Esc => {
                if self.models_open {
                    self.models_open = false;
                } else if self.full {
                    self.full = false;
                } else {
                    self.focus = Focus::Paths;
                }
            }
            code => {
                if self.models_open {
                    self.model_key(code);
                } else {
                    match self.focus {
                        Focus::Prompt => self.edit_prompt(code),
                        Focus::Conversations => self.conversation_key(code),
                        Focus::Chat => self.chat_key(code),
                        Focus::Image | Focus::Paths => self.path_key(code),
                    }
                }
            }
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent) {
        let pos = Position::new(mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(&(index, _)) = self
                    .hits
                    .model_rows
                    .iter()
                    .find(|(_, rect)| rect.contains(pos))
                {
                    self.model_index = index;
                    self.models_open = false;
                    return;
                }
                if let Some(&(id, _)) = self.hits.rows.iter().find(|(_, rect)| rect.contains(pos)) {
                    self.active_mut().selected = Some(id);
                    self.focus = Focus::Paths;
                    return;
                }
                if let Some(&(id, _)) = self
                    .hits
                    .conversation_rows
                    .iter()
                    .find(|(_, rect)| rect.contains(pos))
                {
                    if let Some(index) = self
                        .conversations
                        .iter()
                        .position(|conversation| conversation.id == id)
                    {
                        self.active = index;
                    }
                    self.focus = Focus::Conversations;
                    return;
                }
                if !self.full && self.hits.prompt.contains(pos) {
                    self.focus = Focus::Prompt;
                } else if self.hits.image.contains(pos) || self.hits.thumbnail.contains(pos) {
                    self.focus = Focus::Image;
                } else if !self.full && self.hits.chat.contains(pos) {
                    self.focus = Focus::Chat;
                } else if !self.full && self.hits.conversations.contains(pos) {
                    self.focus = Focus::Conversations;
                } else if self.hits.paths.contains(pos) {
                    self.focus = Focus::Paths;
                }
            }
            MouseEventKind::ScrollUp if self.hits.paths.contains(pos) => self.move_selection(false),
            MouseEventKind::ScrollDown if self.hits.paths.contains(pos) => {
                self.move_selection(true)
            }
            MouseEventKind::ScrollUp if self.hits.chat.contains(pos) => self.scroll_chat(-3),
            MouseEventKind::ScrollDown if self.hits.chat.contains(pos) => self.scroll_chat(3),
            _ => {}
        }
    }

    fn cycle_focus(&mut self, forward: bool) {
        let order = self.focus_order();
        if order.is_empty() {
            return;
        }
        let current = order
            .iter()
            .position(|focus| *focus == self.focus)
            .unwrap_or(0);
        let len = order.len();
        let next = if forward {
            (current + 1) % len
        } else {
            (current + len - 1) % len
        };
        self.focus = order[next];
    }

    fn focus_order(&self) -> Vec<Focus> {
        if self.full {
            vec![Focus::Image, Focus::Paths]
        } else {
            vec![
                Focus::Conversations,
                Focus::Chat,
                Focus::Prompt,
                Focus::Image,
                Focus::Paths,
            ]
        }
    }

    fn model_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Up => self.move_model(false),
            KeyCode::Down => self.move_model(true),
            KeyCode::PageUp => {
                for _ in 0..5 {
                    self.move_model(false);
                }
            }
            KeyCode::PageDown => {
                for _ in 0..5 {
                    self.move_model(true);
                }
            }
            KeyCode::Char(ch @ '1'..='9') => {
                let index = usize::from(ch as u8 - b'1');
                if index < self.models.len() {
                    self.model_index = index;
                    self.models_open = false;
                }
            }
            _ => {}
        }
    }

    fn move_model(&mut self, next: bool) {
        if self.models.is_empty() {
            return;
        }
        if next {
            self.model_index = (self.model_index + 1).min(self.models.len() - 1);
        } else {
            self.model_index = self.model_index.saturating_sub(1);
        }
    }

    fn conversation_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Up => self.move_conversation(false),
            KeyCode::Down => self.move_conversation(true),
            KeyCode::PageUp => {
                for _ in 0..5 {
                    self.move_conversation(false);
                }
            }
            KeyCode::PageDown => {
                for _ in 0..5 {
                    self.move_conversation(true);
                }
            }
            KeyCode::Enter => self.focus = Focus::Prompt,
            _ => {}
        }
    }

    fn chat_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::PageUp => self.scroll_chat(-5),
            KeyCode::PageDown => self.scroll_chat(5),
            other => self.path_key(other),
        }
    }

    fn path_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char(ch @ '1'..='9') => self.select_id(u32::from(ch as u8 - b'0')),
            KeyCode::Left | KeyCode::Up => self.move_selection(false),
            KeyCode::Right | KeyCode::Down => self.move_selection(true),
            KeyCode::PageUp => {
                for _ in 0..5 {
                    self.move_selection(false);
                }
            }
            KeyCode::PageDown => {
                for _ in 0..5 {
                    self.move_selection(true);
                }
            }
            _ => {}
        }
    }

    fn select_id(&mut self, id: u32) {
        let conversation = self.active_mut();
        if conversation.pictures.iter().any(|picture| picture.id == id) {
            conversation.selected = Some(id);
        }
    }

    fn move_selection(&mut self, next: bool) {
        let conversation = self.active_mut();
        let ids: Vec<u32> = conversation
            .pictures
            .iter()
            .map(|picture| picture.id)
            .collect();
        if ids.is_empty() {
            return;
        }
        let index = conversation
            .selected
            .and_then(|id| ids.iter().position(|candidate| *candidate == id));
        let next_index = match index {
            None => 0,
            Some(i) if next => (i + 1).min(ids.len() - 1),
            Some(0) => 0,
            Some(i) => i - 1,
        };
        conversation.selected = Some(ids[next_index]);
    }

    fn scroll_chat(&mut self, delta: i16) {
        let conversation = self.active_mut();
        let next = conversation.chat_scroll as i32 + delta as i32;
        conversation.chat_scroll = next.max(0) as u16;
        conversation.stick = false;
    }

    fn edit_prompt(&mut self, code: KeyCode) {
        match code {
            KeyCode::Backspace => {
                let conversation = self.active_mut();
                if conversation.cursor == 0 {
                    return;
                }
                let mut chars: Vec<char> = conversation.input.chars().collect();
                conversation.cursor -= 1;
                chars.remove(conversation.cursor);
                conversation.input = chars.into_iter().collect();
            }
            KeyCode::Delete => {
                let conversation = self.active_mut();
                let mut chars: Vec<char> = conversation.input.chars().collect();
                if conversation.cursor < chars.len() {
                    chars.remove(conversation.cursor);
                    conversation.input = chars.into_iter().collect();
                }
            }
            KeyCode::Left => {
                let conversation = self.active_mut();
                conversation.cursor = conversation.cursor.saturating_sub(1);
            }
            KeyCode::Right => {
                let conversation = self.active_mut();
                if conversation.cursor < conversation.input.chars().count() {
                    conversation.cursor += 1;
                }
            }
            KeyCode::Home => self.active_mut().cursor = 0,
            KeyCode::End => {
                let conversation = self.active_mut();
                conversation.cursor = conversation.input.chars().count();
            }
            KeyCode::Char(ch) => self.insert_char(ch),
            KeyCode::Up => self.move_prompt_line(false),
            KeyCode::Down => self.move_prompt_line(true),
            _ => {}
        }
    }

    fn insert_char(&mut self, ch: char) {
        let conversation = self.active_mut();
        let mut chars: Vec<char> = conversation.input.chars().collect();
        let at = conversation.cursor.min(chars.len());
        chars.insert(at, ch);
        conversation.cursor = at + 1;
        conversation.input = chars.into_iter().collect();
    }

    fn move_prompt_line(&mut self, down: bool) {
        let conversation = self.active_mut();
        let chars: Vec<char> = conversation.input.chars().collect();
        let cursor = conversation.cursor.min(chars.len());
        let line_start = chars[..cursor]
            .iter()
            .rposition(|ch| *ch == '\n')
            .map(|index| index + 1)
            .unwrap_or(0);
        let column = cursor - line_start;
        if down {
            let Some(break_at) = chars[cursor..].iter().position(|ch| *ch == '\n') else {
                conversation.cursor = chars.len();
                return;
            };
            let next_start = cursor + break_at + 1;
            let next_len = chars[next_start..]
                .iter()
                .position(|ch| *ch == '\n')
                .unwrap_or(chars.len() - next_start);
            conversation.cursor = next_start + column.min(next_len);
        } else if line_start == 0 {
            conversation.cursor = column.min(cursor);
        } else {
            let previous_end = line_start - 1;
            let previous_start = chars[..previous_end]
                .iter()
                .rposition(|ch| *ch == '\n')
                .map(|index| index + 1)
                .unwrap_or(0);
            let previous_len = previous_end - previous_start;
            conversation.cursor = previous_start + column.min(previous_len);
        }
    }

    /// Messages as they would be posted to agentao. Assistant turns keep the
    /// original JSON, which the chat pane does not render.
    fn request_history(&self) -> Vec<crate::stream::Turn> {
        self.active()
            .messages
            .iter()
            .filter(|message| !message.content.trim().is_empty())
            .map(|message| crate::stream::Turn {
                role: match message.role {
                    Role::You => "user".to_string(),
                    Role::Ai => "assistant".to_string(),
                },
                content: message.content.clone(),
            })
            .collect()
    }

    fn submit(&mut self) {
        let text = self.active().input.trim().to_string();
        if text.is_empty() || self.chat.is_some() {
            return;
        }
        {
            let conversation = self.active_mut();
            if conversation.title == "New chat" {
                conversation.title = conversation_title(&text);
            }
            conversation.messages.push(Message {
                role: Role::You,
                content: text,
                speaker: "You".to_string(),
                sent_at: timestamp(),
            });
            conversation.input.clear();
            conversation.cursor = 0;
            conversation.stick = true;
        }
        if !self.live {
            return;
        }
        let history = self.request_history();
        let conversation = self.active;
        let message = self.active().messages.len();
        let speaker = self.model_name();
        let sent_at = timestamp();
        self.active_mut().messages.push(Message {
            role: Role::Ai,
            content: String::new(),
            speaker,
            sent_at,
        });
        let (tx, rx) = mpsc::channel();
        stream::spawn(
            self.config.api_base.clone(),
            self.model_id().to_string(),
            history,
            tx,
        );
        self.chat = Some(ChatStream {
            rx,
            conversation,
            message,
        });
    }

    fn new_conversation(&mut self) {
        let idle = {
            let current = self.active();
            current.messages.is_empty() && current.input.trim().is_empty()
        };
        if idle {
            self.focus = Focus::Prompt;
            return;
        }
        let id = self.next_conversation;
        self.next_conversation = self.next_conversation.saturating_add(1);
        self.conversations.push(Conversation::new(id));
        self.active = self.conversations.len() - 1;
        self.focus = Focus::Prompt;
    }

    fn move_conversation(&mut self, next: bool) {
        if self.conversations.is_empty() {
            return;
        }
        if next {
            self.active = (self.active + 1).min(self.conversations.len() - 1);
        } else {
            self.active = self.active.saturating_sub(1);
        }
    }

    fn active(&self) -> &Conversation {
        &self.conversations[self.active]
    }

    fn active_mut(&mut self) -> &mut Conversation {
        &mut self.conversations[self.active]
    }

    fn load_sample_paths(&mut self) {
        let root = self.config.display_root();
        let paths = self.config.filter_allowed_paths(sample_image_paths(&root));
        self.replace_pictures(paths);
    }

    fn open_selected(&mut self) {
        let Some(path) = self.selected_picture().map(|picture| picture.path.clone()) else {
            self.notice = Some("No candidate selected.".to_string());
            return;
        };
        let Some(allowed) = self.config.allow_path(&path) else {
            self.notice = Some("Path outside --root/--allow.".to_string());
            return;
        };
        match open_external(&allowed) {
            Ok(()) => {
                self.notice = Some(format!("Opened {}", file_name(&allowed.to_string_lossy())));
            }
            Err(error) => {
                self.notice = Some(error);
            }
        }
    }

    fn open_models(&mut self) {
        self.models_open = !self.models_open;
        if self.models_open && self.live {
            self.refresh_models();
        }
    }

    fn refresh_models(&mut self) {
        if self.models_rx.is_some() || !self.live {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.models_rx = Some(rx);
        let api_base = self.config.api_base.clone();
        std::thread::spawn(move || {
            let _ = tx.send(stream::list_models(&api_base));
        });
    }

    fn drain(&mut self) {
        if let Some(rx) = self.models_rx.take() {
            match rx.try_recv() {
                Ok(Ok(models)) => self.apply_models(models),
                Ok(Err(error)) => self.model_error = Some(error),
                Err(TryRecvError::Empty) => self.models_rx = Some(rx),
                Err(TryRecvError::Disconnected) => {
                    if self.models.is_empty() && self.model_error.is_none() {
                        self.model_error = Some("Model list closed before it arrived.".to_string());
                    }
                }
            }
        }
        let Some(chat) = self.chat.take() else {
            return;
        };
        let mut finished = false;
        loop {
            match chat.rx.try_recv() {
                Ok(stream::StreamMsg::Delta(text)) => {
                    self.append_reply(chat.conversation, chat.message, &text);
                }
                Ok(stream::StreamMsg::Context(text)) => {
                    self.append_reply(chat.conversation, chat.message, "\n");
                    self.append_reply(chat.conversation, chat.message, &text);
                    self.apply_reply_images(chat.conversation, chat.message);
                }
                Ok(stream::StreamMsg::Error(text)) => {
                    self.append_reply(chat.conversation, chat.message, &text);
                    finished = true;
                }
                Ok(stream::StreamMsg::Done) => {
                    self.apply_reply_images(chat.conversation, chat.message);
                    finished = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    finished = true;
                    break;
                }
            }
        }
        if !finished {
            self.chat = Some(chat);
        }
    }

    fn append_reply(&mut self, conversation: usize, message: usize, text: &str) {
        let Some(message) = self
            .conversations
            .get_mut(conversation)
            .and_then(|conversation| conversation.messages.get_mut(message))
        else {
            return;
        };
        if !message.content.is_empty() && message.content.ends_with('\n') && text == "\n" {
            return;
        }
        message.content.push_str(text);
        if let Some(conversation) = self.conversations.get_mut(conversation) {
            conversation.stick = true;
        }
    }

    fn apply_reply_images(&mut self, conversation: usize, message: usize) {
        let Some(text) = self
            .conversations
            .get(conversation)
            .and_then(|conversation| conversation.messages.get(message))
            .map(|message| message.content.clone())
        else {
            return;
        };
        let paths = match stream::json_image_paths(&text) {
            Some(paths) if !paths.is_empty() => paths,
            _ => {
                if let Some(conversation) = self.conversations.get_mut(conversation) {
                    conversation.pictures.clear();
                    conversation.selected = None;
                    conversation.path_scroll = 0;
                }
                return;
            }
        };
        let raw_count = paths.len();
        let paths = self.config.filter_allowed_paths(paths);
        if paths.is_empty() && raw_count > 0 {
            self.notice = Some(format!(
                "Blocked {raw_count} path(s) outside --root/--allow."
            ));
        } else if !paths.is_empty() {
            self.notice = Some(format!("{} candidate(s).", paths.len()));
        }
        let notes = descriptions_by_path(&text);
        let mut pictures = pictures_from_paths(paths);
        for picture in &mut pictures {
            if let Some(note) = notes.get(&picture.path) {
                picture.description = note.clone();
            }
        }
        let selected = pictures.first().map(|picture| picture.id);
        if let Some(conversation) = self.conversations.get_mut(conversation) {
            conversation.pictures = pictures;
            conversation.selected = selected;
            conversation.path_scroll = 0;
        }
    }

    fn apply_models(&mut self, models: Vec<stream::RemoteModel>) {
        if models.is_empty() {
            self.model_error = Some("The server returned no models.".to_string());
            return;
        }
        let current = self.model_id().to_string();
        self.model_index = models
            .iter()
            .position(|model| model.id == current)
            .unwrap_or(0);
        self.models = models;
        self.model_error = None;
    }

    fn model_id(&self) -> &str {
        self.models
            .get(self.model_index)
            .map(|model| model.id.as_str())
            .unwrap_or("general")
    }

    fn model_name(&self) -> String {
        self.models
            .get(self.model_index)
            .map(|model| model.name.clone())
            .unwrap_or_else(|| "Agent".to_string())
    }

    fn model_label(&self) -> String {
        if let Some(model) = self.models.get(self.model_index) {
            model.name.clone()
        } else if self.model_error.is_some() {
            "—".to_string()
        } else {
            "…".to_string()
        }
    }

    fn replace_pictures(&mut self, paths: Vec<String>) {
        let pictures = pictures_from_paths(paths);
        let selected = pictures.first().map(|picture| picture.id);
        let conversation = self.active_mut();
        conversation.pictures = pictures;
        conversation.selected = selected;
        conversation.path_scroll = 0;
    }

    fn ensure_preview(&mut self) {
        let index = {
            let conversation = self.active();
            let Some(id) = conversation.selected else {
                return;
            };
            conversation
                .pictures
                .iter()
                .position(|picture| picture.id == id && !picture.preview_tried)
        };
        let Some(index) = index else {
            return;
        };
        let path = self.active().pictures[index].path.clone();
        let pixels = if self.config.allow_path(&path).is_some() {
            load_preview(&path)
        } else {
            None
        };
        let picture = &mut self.active_mut().pictures[index];
        if let Some(image) = pixels.as_ref() {
            if picture.width == 0 || picture.height == 0 {
                picture.width = image.width() as u16;
                picture.height = image.height() as u16;
            }
        }
        picture.pixels = pixels;
        picture.scaled = None;
        picture.scaled_key = None;
        picture.preview_tried = true;
    }

    fn scaled_thumbnail(&mut self, cols: u32, rows: u32) -> Option<image::RgbaImage> {
        let id = self.active().selected?;
        let index = self
            .active()
            .pictures
            .iter()
            .position(|picture| picture.id == id)?;
        if self.active().pictures[index].scaled_key == Some((cols, rows)) {
            return self.active().pictures[index].scaled.clone();
        }
        let source = self.active().pictures[index].pixels.clone()?;
        let scaled = if source.width() == cols && source.height() == rows {
            source
        } else {
            image::imageops::resize(&source, cols, rows, image::imageops::FilterType::Lanczos3)
        };
        let picture = &mut self.active_mut().pictures[index];
        picture.scaled_key = Some((cols, rows));
        picture.scaled = Some(scaled.clone());
        Some(scaled)
    }

    fn on_tick(&mut self) {
        self.cursor_on = !self.cursor_on;
    }
}

fn sample_image_paths(root: &str) -> Vec<String> {
    let mut paths = Vec::new();
    collect_images(Path::new(root), 0, &mut paths);
    paths.sort();
    paths
}

fn collect_images(dir: &Path, depth: usize, out: &mut Vec<String>) {
    if depth > 3 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            collect_images(&path, depth + 1, out);
        } else if is_image(&path) {
            out.push(path.to_string_lossy().into_owned());
        }
    }
}

fn is_image(path: &Path) -> bool {
    let ext = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff"
    )
}

struct PictureView {
    id: u32,
    path: String,
    description: String,
    width: u16,
    height: u16,
}

impl Message {
    fn shown(&self) -> String {
        match self.role {
            Role::You => self.content.clone(),
            Role::Ai => visible_reply(&self.content),
        }
    }
}

fn hud() -> Style {
    Style::new().bg(VOID).fg(INK)
}

fn descriptions_by_path(text: &str) -> std::collections::HashMap<String, String> {
    let mut notes = std::collections::HashMap::new();
    let mut index = 0;
    while index < text.len() {
        let rest = &text[index..];
        let Some(ch) = rest.chars().next() else {
            break;
        };
        if ch == '{' || ch == '[' {
            let mut stream =
                serde_json::Deserializer::from_str(rest).into_iter::<serde_json::Value>();
            if let Some(Ok(value)) = stream.next() {
                collect_path_notes(&value, &mut notes);
                index += stream.byte_offset().max(ch.len_utf8());
                continue;
            }
        }
        index += ch.len_utf8();
    }
    notes
}

fn collect_path_notes(
    value: &serde_json::Value,
    notes: &mut std::collections::HashMap<String, String>,
) {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(path) = map.get("path").and_then(|path| path.as_str()) {
                let note = map
                    .get("description")
                    .and_then(|note| note.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if !note.is_empty() {
                    notes.insert(path.to_string(), note);
                }
            }
            for child in map.values() {
                collect_path_notes(child, notes);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_path_notes(item, notes);
            }
        }
        serde_json::Value::String(text) => {
            if let Ok(inner) = serde_json::from_str::<serde_json::Value>(text) {
                collect_path_notes(&inner, notes);
            }
        }
        _ => {}
    }
}

fn pictures_from_paths(paths: Vec<String>) -> Vec<Picture> {
    paths
        .into_iter()
        .enumerate()
        .map(|(index, path)| {
            let (width, height) = stream::image_size(&path).unwrap_or((0, 0));
            Picture {
                id: index as u32 + 1,
                description: sample_description(&path),
                path,
                width,
                height,
                pixels: None,
                preview_tried: false,
                scaled_key: None,
                scaled: None,
            }
        })
        .collect()
}

fn conversation_title(text: &str) -> String {
    let line = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("New chat")
        .trim();
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= 28 {
        line.to_string()
    } else {
        format!("{}…", chars.iter().take(27).collect::<String>())
    }
}

fn size_label(width: u16, height: u16) -> String {
    if width > 0 && height > 0 {
        format!("{width}x{height}")
    } else {
        "—".to_string()
    }
}

fn sample_description(path: &str) -> String {
    format!(
        "Sample agent note for {}. Still frame from the local archive.",
        file_name(path)
    )
}

fn panel(title: &str, focused: bool) -> Block<'static> {
    let border = if focused { CYAN } else { CYAN_DIM };
    let title_color = if focused { CYAN } else { INK };
    Block::bordered()
        .border_style(Style::new().fg(border))
        .style(hud())
        .title(Span::styled(
            format!(" {title} "),
            Style::new().fg(title_color).bold(),
        ))
}

fn wrap_message(message: &Message, width: usize) -> Vec<Line<'static>> {
    let style = match message.role {
        Role::You => Style::new().fg(CYAN).bold(),
        Role::Ai => Style::new().fg(MAGENTA).bold(),
    };
    let mut lines = vec![Line::from(Span::styled(
        format!("[{}] {}", message.speaker, message.sent_at),
        style,
    ))];
    let body = message.shown();
    if !body.is_empty() {
        lines.extend(wrap_body("", Style::new().fg(INK), &body, width, false));
    }
    lines
}

fn wrap_body(
    label: &str,
    style: Style,
    text: &str,
    width: usize,
    inline: bool,
) -> Vec<Line<'static>> {
    let prefix_len = label.chars().count();
    if width == 0 {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut first = inline;
    for paragraph in text.split('\n') {
        let words: Vec<&str> = paragraph.split_whitespace().collect();
        if words.is_empty() {
            push_message_line(&mut lines, label, style, prefix_len, first, "");
            first = false;
            continue;
        }
        let limit = width.saturating_sub(prefix_len).max(1);
        let mut current = String::new();
        for word in words {
            let gap = if current.is_empty() { 0 } else { 1 };
            if !current.is_empty() && current.chars().count() + gap + word.chars().count() > limit {
                push_message_line(&mut lines, label, style, prefix_len, first, &current);
                first = false;
                current = word.to_string();
            } else {
                if gap == 1 {
                    current.push(' ');
                }
                current.push_str(word);
            }
        }
        if !current.is_empty() {
            push_message_line(&mut lines, label, style, prefix_len, first, &current);
            first = false;
        }
    }
    lines
}

fn push_message_line(
    lines: &mut Vec<Line<'static>>,
    label: &str,
    style: Style,
    prefix_len: usize,
    first: bool,
    text: &str,
) {
    if first {
        lines.push(Line::from(vec![
            Span::styled(label.to_string(), style),
            Span::raw(text.to_string()),
        ]));
    } else {
        lines.push(Line::from(format!("{}{text}", " ".repeat(prefix_len))));
    }
}

fn timestamp() -> String {
    std::process::Command::new("date")
        .arg("+%Y-%m-%d %H:%M")
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "—".to_string())
}

fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(path)
}

fn fit_end(text: &str, width: usize) -> String {
    let count = text.chars().count();
    if width == 0 || count <= width {
        return text.to_string();
    }
    if width == 1 {
        return "…".to_string();
    }
    let skip = count - (width - 1);
    let tail: String = text.chars().skip(skip).collect();
    format!("…{tail}")
}

fn load_preview(path: &str) -> Option<image::RgbaImage> {
    let image = image::open(path).ok()?.into_rgba8();
    let (width, height) = (image.width(), image.height());
    // Keep enough pixels that the later fit onto the cell grid stays sharp.
    let max = 1600u32;
    if width <= max && height <= max {
        return Some(image);
    }
    let scale = (max as f32 / width as f32).min(max as f32 / height as f32);
    let target_w = ((width as f32) * scale).max(1.0) as u32;
    let target_h = ((height as f32) * scale).max(1.0) as u32;
    Some(image::imageops::resize(
        &image,
        target_w,
        target_h,
        image::imageops::FilterType::Lanczos3,
    ))
}

fn open_external(path: &Path) -> Result<(), String> {
    let path = path
        .to_str()
        .ok_or_else(|| "Path is not valid UTF-8.".to_string())?;
    let mut command = if cfg!(target_os = "macos") {
        let mut command = Command::new("open");
        command.arg(path);
        command
    } else if cfg!(target_os = "windows") {
        let mut command = Command::new("cmd");
        command.args(["/C", "start", "", path]);
        command
    } else {
        let mut command = Command::new("xdg-open");
        command.arg(path);
        command
    };
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Could not open viewer: {error}"))
}

fn paint_image(frame: &mut Frame, area: Rect, image: &image::RgbaImage) {
    if area.width < 2 || area.height < 2 {
        return;
    }
    let pixel_rows = u32::from(area.height) * 2;
    let (cols, rows) = fitted_size(
        image.width(),
        image.height(),
        u32::from(area.width),
        pixel_rows,
    );
    if cols == 0 || rows == 0 {
        return;
    }
    let scaled = if image.width() == cols && image.height() == rows {
        image.clone()
    } else {
        image::imageops::resize(image, cols, rows, image::imageops::FilterType::Lanczos3)
    };
    let cell_rows = (rows as u16).div_ceil(2);
    let origin_x = area.x + (area.width - cols as u16) / 2;
    let origin_y = area.y + (area.height - cell_rows) / 2;
    let buffer = frame.buffer_mut();
    for y in (0..rows).step_by(2) {
        for x in 0..cols {
            let top = blend(*scaled.get_pixel(x, y));
            let bottom = if y + 1 < rows {
                blend(*scaled.get_pixel(x, y + 1))
            } else {
                (4, 8, 18)
            };
            let cell_x = origin_x + x as u16;
            let cell_y = origin_y + (y as u16) / 2;
            if let Some(cell) = buffer.cell_mut(Position::new(cell_x, cell_y)) {
                cell.set_symbol("▀");
                cell.set_fg(Color::Rgb(top.0, top.1, top.2));
                cell.set_bg(Color::Rgb(bottom.0, bottom.1, bottom.2));
            }
        }
    }
}

fn fitted_size(image_w: u32, image_h: u32, cols: u32, pixel_rows: u32) -> (u32, u32) {
    if image_w == 0 || image_h == 0 || cols == 0 || pixel_rows == 0 {
        return (0, 0);
    }
    let scale = (cols as f32 / image_w as f32).min(pixel_rows as f32 / image_h as f32);
    let width = ((image_w as f32) * scale).floor().max(1.0) as u32;
    let height = ((image_h as f32) * scale).floor().max(1.0) as u32;
    (width.min(cols), height.min(pixel_rows))
}

fn cursor_position(text: &str, cursor: usize) -> (usize, usize) {
    let mut row = 0;
    let mut column = 0;
    for (index, ch) in text.chars().enumerate() {
        if index == cursor {
            break;
        }
        if ch == '\n' {
            row += 1;
            column = 0;
        } else {
            column += 1;
        }
    }
    (row, column)
}

fn prompt_cursor_line(line: &str, column: usize, prefix: &str) -> Line<'static> {
    let chars: Vec<char> = line.chars().collect();
    let column = column.min(chars.len());
    let before: String = chars[..column].iter().collect();
    let under = chars.get(column).copied();
    let after: String = if column < chars.len() {
        chars[column + 1..].iter().collect()
    } else {
        String::new()
    };
    let mut spans = vec![Span::raw(prefix.to_string()), Span::raw(before)];
    match under {
        Some(ch) => {
            spans.push(Span::styled(ch.to_string(), Style::new().bg(CYAN).fg(VOID)));
            spans.push(Span::raw(after));
        }
        None => spans.push(Span::styled(" ", Style::new().bg(CYAN).fg(VOID))),
    }
    Line::from(spans)
}

/// Chat text for an assistant turn: descriptions from JSON, without the JSON.
fn visible_reply(raw: &str) -> String {
    let descriptions = extract_descriptions(raw);
    let prose = strip_json(raw);
    let prose = prose.trim();
    if descriptions.is_empty() {
        prose.to_string()
    } else if prose.is_empty() {
        descriptions.join("\n\n")
    } else {
        format!("{prose}\n\n{}", descriptions.join("\n\n"))
    }
}

fn extract_descriptions(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut index = 0;
    while index < text.len() {
        let rest = &text[index..];
        let Some(ch) = rest.chars().next() else {
            break;
        };
        if ch == '{' || ch == '[' {
            let mut stream =
                serde_json::Deserializer::from_str(rest).into_iter::<serde_json::Value>();
            if let Some(Ok(value)) = stream.next() {
                collect_descriptions(&value, &mut found);
                index += stream.byte_offset().max(ch.len_utf8());
                continue;
            }
        }
        index += ch.len_utf8();
    }
    found
}

fn collect_descriptions(value: &serde_json::Value, found: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(serde_json::Value::String(description)) = map.get("description") {
                let description = description.trim();
                if !description.is_empty() {
                    found.push(description.to_string());
                }
            }
            for (key, child) in map {
                if key != "description" {
                    collect_descriptions(child, found);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_descriptions(item, found);
            }
        }
        serde_json::Value::String(text) => {
            if let Ok(inner) = serde_json::from_str::<serde_json::Value>(text) {
                collect_descriptions(&inner, found);
            }
        }
        _ => {}
    }
}

fn strip_json(text: &str) -> String {
    let mut prose = String::new();
    let mut index = 0;
    while index < text.len() {
        let rest = &text[index..];
        let Some(ch) = rest.chars().next() else {
            break;
        };
        if ch == '{' || ch == '[' {
            let mut stream =
                serde_json::Deserializer::from_str(rest).into_iter::<serde_json::Value>();
            if let Some(Ok(_)) = stream.next() {
                index += stream.byte_offset().max(ch.len_utf8());
                if !prose.is_empty() && !prose.ends_with(' ') {
                    prose.push(' ');
                }
                continue;
            }
        }
        prose.push(ch);
        index += ch.len_utf8();
    }
    prose.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn blend(pixel: image::Rgba<u8>) -> (u8, u8, u8) {
    let alpha = f32::from(pixel[3]) / 255.0;
    let mix = |channel: u8, background: f32| -> u8 {
        (f32::from(channel) * alpha + background * (1.0 - alpha)).round() as u8
    };
    (mix(pixel[0], 4.0), mix(pixel[1], 8.0), mix(pixel[2], 18.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::Terminal;

    fn scratch(name: &str, files: &[&str]) -> (App, String) {
        let dir = format!("/tmp/photao-{name}");
        let path = Path::new(&dir);
        let _ = std::fs::remove_dir_all(path);
        std::fs::create_dir_all(path).unwrap();
        for file in files {
            let image = image::RgbaImage::from_pixel(16, 16, image::Rgba([20, 180, 220, 255]));
            image.save(path.join(file)).unwrap();
        }
        let mut app = App::with_root(&dir);
        app.live = false;
        (app, dir)
    }

    fn draw(app: &mut App, width: u16, height: u16) -> Buffer {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| app.render(frame)).unwrap();
        terminal.backend().buffer().clone()
    }

    fn text_of(buffer: &Buffer) -> String {
        let area = buffer.area();
        let mut out = String::new();
        for y in area.y..area.y + area.height {
            for x in area.x..area.x + area.width {
                out.push_str(buffer[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn row_of(screen: &str, needle: &str) -> usize {
        screen
            .lines()
            .position(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("{needle} missing\n{screen}"))
    }

    #[test]
    fn layout_keeps_prompt_beside_the_image_and_lists_paths() {
        let (mut app, dir) = scratch("layout", &[]);
        let screen = text_of(&draw(&mut app, 120, 40));
        assert!(screen.contains("Candidates"), "{screen}");
        assert!(screen.contains(&dir), "{screen}");
        assert!(screen.contains("Ctrl+C: Quit"), "{screen}");
        assert!(screen.contains("Ctrl+O"), "{screen}");
        assert!(!screen.contains("q: Quit"), "{screen}");
        assert_eq!(app.focus, Focus::Prompt);
        assert!(screen.contains("PHOTAO"), "{screen}");
        assert!(screen.contains(">>"), "{screen}");
        let chat = row_of(&screen, "Chat History");
        let conversations = row_of(&screen, "Conversations");
        let image = row_of(&screen, "Image View");
        let thumbnail = row_of(&screen, "Thumbnail");
        let prompt = row_of(&screen, "Prompt Input");
        let paths = row_of(&screen, "Candidates");
        assert_eq!(conversations, image, "{screen}");
        assert!(thumbnail > image, "{screen}");
        assert!(chat > conversations, "{screen}");
        assert!(paths > thumbnail, "{screen}");
        assert_eq!(prompt, paths, "{screen}");
        assert_eq!(app.hits.conversations.height, BOX_HEIGHT, "{screen}");
        assert_eq!(app.hits.prompt.height, BOX_HEIGHT, "{screen}");
        assert_eq!(app.hits.paths.height, BOX_HEIGHT, "{screen}");
        assert!(screen.contains("[1]"), "{screen}");
        assert!(screen.contains("Ctrl+F"), "{screen}");
        assert!(screen.contains("Shift+Enter"), "{screen}");
    }

    #[test]
    fn selecting_a_path_shows_that_image_and_its_description() {
        let (mut app, _) = scratch("select", &["one.png", "two.png"]);
        app.load_sample_paths();
        assert!(app.active().pictures.len() >= 2);
        app.focus = Focus::Paths;
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        let picture = app.selected_picture().unwrap();
        let name = file_name(&picture.path).to_string();
        let screen = text_of(&draw(&mut app, 140, 40));
        assert!(screen.contains(&name), "{screen}");
        assert!(screen.contains("Description:"), "{screen}");
        assert!(screen.contains("Sample agent note for"), "{screen}");
        let buffer = draw(&mut app, 140, 40);
        assert!(
            buffer.content().iter().any(|cell| cell.symbol() == "▀"),
            "selected image should be painted into the view"
        );
    }

    #[test]
    fn lists_images_from_downloads_and_arrows_move() {
        let (mut app, dir) = scratch("lists", &["one.png", "two.png"]);
        app.load_sample_paths();
        assert!(
            app.active()
                .pictures
                .iter()
                .all(|picture| picture.path.starts_with(&dir)),
            "{:?}",
            app.active()
                .pictures
                .iter()
                .map(|picture| &picture.path)
                .collect::<Vec<_>>()
        );
        assert!(app.active().pictures.len() >= 2);
        let first = app.active().pictures[0].path.clone();
        let second = app.active().pictures[1].path.clone();
        app.focus = Focus::Paths;
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(
            app.selected_picture().map(|picture| picture.path.as_str()),
            Some(second.as_str())
        );
        app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(
            app.selected_picture().map(|picture| picture.path.as_str()),
            Some(first.as_str())
        );
        let screen = text_of(&draw(&mut app, 120, 36));
        assert!(screen.contains(&first) || screen.contains("…"), "{screen}");
    }

    #[test]
    fn submit_stores_the_prompt_without_a_fake_reply() {
        let (mut app, _) = scratch("submit", &["one.png", "two.png"]);
        app.focus = Focus::Prompt;
        for ch in "show images".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app
            .active()
            .messages
            .iter()
            .all(|message| message.role == Role::You));
        assert_eq!(app.request_history()[0].content, "show images");
        assert!(app.active().input.is_empty());
        let screen = text_of(&draw(&mut app, 120, 36));
        assert!(!screen.contains("\"description\""), "{screen}");
        let lines: Vec<&str> = screen.lines().collect();
        let header = lines
            .iter()
            .position(|line| line.contains("[You] "))
            .unwrap_or_else(|| panic!("{screen}"));
        assert!(!lines[header].contains("show images"), "{screen}");
        assert!(lines[header + 1].contains("show images"), "{screen}");
    }

    #[test]
    fn model_picker_lists_server_models_and_selects_one() {
        let (mut app, _) = scratch("models", &[]);
        app.apply_models(vec![
            stream::RemoteModel {
                id: "general".to_string(),
                name: "General".to_string(),
            },
            stream::RemoteModel {
                id: "knowledge".to_string(),
                name: "Knowledge".to_string(),
            },
        ]);
        app.models_open = true;
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(app.model_id(), "knowledge");
        let screen = text_of(&draw(&mut app, 120, 40));
        assert!(screen.contains("general"), "{screen}");
        assert!(screen.contains("knowledge"), "{screen}");
        assert!(screen.contains("[Model: Knowledge]"), "{screen}");
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!app.models_open);
    }

    #[test]
    fn ctrl_g_opens_the_model_list() {
        let (mut app, _) = scratch("model-key", &[]);
        app.focus = Focus::Prompt;
        app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        assert!(app.models_open);
        assert!(app.active().input.is_empty());
    }

    #[test]
    fn paths_show_only_when_the_reply_json_has_images() {
        let (mut app, dir) = scratch("paths", &["one.png"]);
        app.load_sample_paths();
        assert_eq!(app.active().pictures.len(), 1);
        app.active_mut().messages.push(Message {
            role: Role::Ai,
            content: format!("see {dir}/one.png"),
            speaker: "General".to_string(),
            sent_at: "2026-12-04 17:15".to_string(),
        });
        app.apply_reply_images(0, 0);
        assert!(app.active().pictures.is_empty());
        let path = format!("{dir}/one.png");
        app.active_mut().messages[0].content =
            format!(r#"{{"images":[{{"path":"{path}","description":"A frame"}}]}}"#);
        app.apply_reply_images(0, 0);
        assert_eq!(app.active().pictures.len(), 1);
        assert_eq!(app.active().pictures[0].description, "A frame");
        let screen = text_of(&draw(&mut app, 120, 40));
        let lines: Vec<&str> = screen.lines().collect();
        let header = lines
            .iter()
            .position(|line| line.contains("[General] 2026-12-04 17:15"))
            .unwrap_or_else(|| panic!("{screen}"));
        assert!(
            !lines[header].contains("A frame"),
            "message should not share the header line\n{screen}"
        );
        assert!(
            lines[header + 1].contains("A frame"),
            "{screen}"
        );
    }

    #[test]
    fn shift_enter_inserts_a_newline_without_sending() {
        let (mut app, _) = scratch("shift", &[]);
        app.focus = Focus::Prompt;
        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
        app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_eq!(app.active().input, "a\nb");
        assert!(app.active().messages.is_empty());
        app.active_mut().input.clear();
        app.active_mut().cursor = 0;
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
        assert_eq!(app.active().input, "\n");
        assert!(app.active().messages.is_empty());
        let (lines, _, _) = app.prompt_text();
        let second: String = lines[1]
            .spans
            .iter()
            .map(|span| span.content.clone())
            .collect();
        assert!(!second.contains(">>"), "{second}");
    }

    #[test]
    fn q_does_not_quit_and_ctrl_c_does() {
        let (mut app, _) = scratch("quit", &[]);
        app.focus = Focus::Paths;
        app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        assert!(app.running);
        app.focus = Focus::Prompt;
        app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        assert!(app.running);
        assert_eq!(app.active().input, "q");
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(!app.running);
    }

    #[test]
    fn full_view_hides_chat_and_prompt() {
        let (mut app, _) = scratch("full", &[]);
        app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
        let screen = text_of(&draw(&mut app, 100, 30));
        assert!(app.full);
        assert!(!screen.contains("Chat History"), "{screen}");
        assert!(!screen.contains("Conversations"), "{screen}");
        assert!(!screen.contains("Prompt Input"), "{screen}");
        assert!(screen.contains("Image View — Full"), "{screen}");
        assert!(screen.contains("Candidates"), "{screen}");
    }

    #[test]
    fn reply_paths_outside_root_are_dropped() {
        let (mut app, dir) = scratch("allow", &["one.png"]);
        let inside = format!("{dir}/one.png");
        let outside = "/tmp/photao-not-under-root.png".to_string();
        app.active_mut().messages.push(Message {
            role: Role::Ai,
            content: format!(
                r#"{{"images":[{{"path":"{inside}","description":"In"}},{{"path":"{outside}","description":"Out"}}]}}"#
            ),
            speaker: "General".to_string(),
            sent_at: "2026-12-04 17:15".to_string(),
        });
        app.apply_reply_images(0, 0);
        assert_eq!(app.active().pictures.len(), 1);
        assert_eq!(app.active().pictures[0].path, inside);
        assert_eq!(app.active().pictures[0].description, "In");
    }

    #[test]
    fn conversations_keep_separate_histories() {
        let (mut app, _) = scratch("chats", &["one.png"]);
        app.focus = Focus::Prompt;
        for ch in "alpha".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL));
        assert_eq!(app.conversations.len(), 2);
        assert_eq!(app.active, 1);
        assert!(app.active().messages.is_empty());
        assert_eq!(app.conversations[0].title, "alpha");
        app.focus = Focus::Conversations;
        app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(app.active, 0);
        let screen = text_of(&draw(&mut app, 120, 40));
        assert!(screen.contains("alpha"), "{screen}");
        assert!(screen.contains("New chat"), "{screen}");
        assert!(row_of(&screen, "Conversations") < row_of(&screen, "Chat History"));
    }
}
