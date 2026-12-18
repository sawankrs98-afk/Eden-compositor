mod compositor;
mod demo;
mod keyboard;
mod pointer;
mod render;
mod server;
mod window;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let demo = std::env::args().any(|arg| arg == "--demo");
    window::run(demo, std::env::args().any(|arg| arg == "--foot"))
}
