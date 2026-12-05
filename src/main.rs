mod heartbeat;
mod monitor;
mod stream;
mod viewer;

fn main() -> std::io::Result<()> {
    viewer::main()
}
