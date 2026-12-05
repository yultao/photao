use std::io::Result;

use ratatui::{DefaultTerminal, Frame};
use ratatui::widgets::{Block, Paragraph};
use ratatui::style::{Style, Color};
use std::time::{Duration, Instant};
use ratatui::crossterm::event;
use ratatui::crossterm::event::{Event, KeyEvent, KeyCode};


const TICK_RATE: Duration = Duration::from_millis(1000);

pub fn main() -> std::io::Result<()> {
    ratatui::run(|terminal| App::new().run(terminal))
}

struct App {
    running: bool,
    ticks: u32,
}

impl App {
    fn new() -> Self {
        Self {
            running: true,
            ticks: 0,
        }
    }
    fn run(&mut self, terminal: &mut DefaultTerminal) -> std::io::Result<()>  {
        let mut last_tick = Instant::now();
        while self.running {
            // println!("here 2");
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

    fn render(&mut self, frame: &mut Frame) {
        

        let text = format!(
            "Ratatui Monitor is alive! Ticks: {}", self.ticks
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
        self.ticks += 1;
    }

}
