use std::io::Result;

use ratatui::{DefaultTerminal, Frame};
use ratatui::widgets::{Block, Paragraph};
use ratatui::style::{Style, Color};
use std::time::{Duration, Instant};
use ratatui::crossterm::event;
use ratatui::crossterm::event::{Event, KeyEvent, KeyCode};
use ratatui::layout::{Layout, Constraint};
use std::io::stdout;
use ratatui::crossterm::{
    execute,
    event::{EnableMouseCapture, DisableMouseCapture},
};
const TICK_RATE: Duration = Duration::from_millis(1000);

pub fn main() -> std::io::Result<()> {
    
    ratatui::run(|terminal| App::new().run(terminal))
    
}

struct App {
    running: bool
}

impl App {
    fn new() -> Self {
        Self {
            running: true
        }
    }
    fn run(&mut self, terminal: &mut DefaultTerminal) -> std::io::Result<()>  {
        let mut last_tick = Instant::now();
        while self.running {
            terminal.draw(|frame| self.render(frame))?;
            let timeout = TICK_RATE.saturating_sub(last_tick.elapsed());
            if event::poll(timeout)? {
                // read takes the event. We only care about key presses here.
                if let Event::Key(key) = event::read()? {
                    self.handle_key(key);
                }
            }

            // If half a second has passed, refresh the numbers.
            if last_tick.elapsed() >= TICK_RATE {
                self.on_tick();
                last_tick = Instant::now();
            }
        }
        Ok(())
    }
    // render draws the whole screen, fresh, every frame.
    fn render(&mut self, frame: &mut Frame) {
        // Layout::vertical stacks rectangles top to bottom.
        // Length is a fixed height. Fill(1) takes whatever space is left over.
        // areas gives the rectangles back as an array we can name in one go.
        let [header, top, history, processes, footer] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Length(10),
            Constraint::Length(10),
            Constraint::Fill(1),
            Constraint::Length(1),
        ])
        .areas(frame.area());

        // Split the top row side by side: CPU on the left, memory on the right.
        let [cpu, memory] =
            Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(top);

        // For now every area gets an empty bordered box, so we can see the skeleton.
        frame.render_widget(Block::bordered().title("Ratatui Monitor"), header);
        frame.render_widget(Block::bordered().title("CPU"), cpu);
        frame.render_widget(Block::bordered().title("Memory"), memory);
        frame.render_widget(Block::bordered().title("History"), history);
        frame.render_widget(Block::bordered().title("Processes"), processes);
        frame.render_widget(Paragraph::new("q quit"), footer);
    }

    fn render2(&mut self, frame: &mut Frame) {
        let text = format!(
            "Ratatui Monitor is alive!"
        );
        // render_widget draws a widget into a rectangle. frame.area() is the whole terminal.
        frame.render_widget(Paragraph::new(text), frame.area());
        

    }
    fn handle_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('q') => {
                self.running = false;
            }
            _ => {}
        }
    }
    fn on_tick(&mut self) {
        
    }

}
