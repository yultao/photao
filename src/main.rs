mod config;
mod stream;
mod viewer;

fn main() -> std::io::Result<()> {
    let config = match config::Config::from_env_and_args() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("photao: {error}");
            eprintln!("Try `photao --help`.");
            std::process::exit(2);
        }
    };
    viewer::main(config)
}
