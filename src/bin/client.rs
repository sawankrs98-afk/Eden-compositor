#[path = "../demo.rs"]
mod demo;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    if !display.starts_with("eden-") {
        return Err("Use cargo run -- --demo or run the client command printed by Eden.".into());
    }

    let conn = wayland_client::Connection::connect_to_env().map_err(|err| {
        format!("Cannot connect to {display} ({err}). Start Eden first with cargo run, or run both with cargo run -- --demo.")
    })?;
    demo::run(conn, 60, 300)
}
