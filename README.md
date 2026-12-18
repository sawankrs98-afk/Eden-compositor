# Eden

A nested Wayland compositor written in Rust. Eden runs in a window on your Linux desktop, accepts clients on its own Wayland socket, and composites their shared-memory buffers on the CPU.

I built Eden to follow a frame from a client process to the screen. The [original C and Rust experiments](rough-implementation/) cover the individual pieces. The [compositor](src/) brings them together with Smithay, Winit, and Softbuffer.

## Try it

Use a Linux graphical session with a Rust toolchain that supports edition 2024, Cargo, Wayland development libraries, and libxkbcommon. Install [foot](https://codeberg.org/dnkl/foot) for the terminal example.

From the repository root, choose one command.

| Command | What to expect |
| --- | --- |
| `cargo run -- --demo` | A bundled XDG client moves a yellow square for about 18 seconds, then closes. |
| `cargo run -- --foot` | Eden launches a foot terminal after presenting its first frame. |
| `cargo run` | An empty desktop listening for clients. |

Leave your host's `WAYLAND_DISPLAY` unchanged when starting Eden. Inside a nested terminal, run `echo "$WAYLAND_DISPLAY"` to check which compositor it uses. The name should match the one Eden printed at startup.

To connect another terminal from the host, use Eden's printed socket name in place of `eden-0` if it differs.

```sh
WAYLAND_DISPLAY=eden-0 foot -o csd.preferred=none -W 72x22
```

## Controls

| Input | Action |
| --- | --- |
| Click a window | Focus it and bring it to the front |
| Alt + left drag | Move a window |
| Alt + Enter | Launch another terminal |
| Alt + F4 | Ask the focused application to close |
| Click the background | Clear keyboard focus |

Eden forwards regular keys, pointer buttons, and vertical scrolling to clients. Your host compositor may intercept some shortcuts. Close the host window to exit Eden.

## How a frame reaches the screen

1. [The server](src/server.rs) accepts a client, negotiates an XDG toplevel, and processes surface commits.
2. On a buffer commit, Eden checks the dimensions, offset, and row stride before copying pixels from shared memory and releasing the buffer.
3. [The window manager](src/window.rs) tracks each surface's position, focus, and stacking order. A new frame updates the existing window in place.
4. [The renderer](src/render.rs) clips each frame to the host window, blends pixels back to front, and draws the focus outline and cursor.

## Scope and testing

Eden targets single-surface XDG applications using XRGB8888 or ARGB8888 at scale 1. GPU buffers, XWayland, popup menus, subsurface composition, and interactive client resizing are outside the current implementation.

```sh
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```

The default tests cover rendering, buffer validation, focus, shortcuts, and seat initialization. Run the separate client/server test on a machine with unrestricted local socket I/O.

```sh
cargo test --locked --bin eden client_frames -- --ignored
```

**Known issue.** Foot has reported a broken pipe during startup. Live operation still needs verification. If it happens, check the last Eden log message for host frame presentation, XDG configuration, or the first mapped client frame. The bundled demo exercises the same XDG handshake without requiring foot.
