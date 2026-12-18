// This server accepts a client's wl_surface, reads its committed shared-memory
// pixels, and saves each frame as a PPM image so we can inspect the result.
//
// The client attaches a buffer first. That changes the surface's pending
// state. The client then commits, making the new state current. We read the
// current state in CompositorHandler::commit below.
//
// Start the server:
//   XDG_RUNTIME_DIR=/tmp/wl6 cargo run --bin round6_surfaces
//
// In another terminal, use the socket name printed by the server:
//   XDG_RUNTIME_DIR=/tmp/wl6 WAYLAND_DISPLAY=wayland-1 cargo run --bin round6_client
//
// Each received frame is saved under /tmp/round6-frame-NNN.ppm.

// `Arc` = Atomically Reference Counted pointer: a heap value shared by many
// owners. Wayland requires per-client data to be shared like this.
use std::sync::Arc;
// We write one PPM file per received frame, so we need file handling.
use std::fs::File;
use std::io::Write;
// `OwnedFd` = "a file descriptor we own (and close when it is dropped)".
// We duplicate the display's socket fd so calloop can own a copy without
// borrowing the display (the display itself moves into an event-loop closure).
use std::os::fd::OwnedFd;

use smithay::{
    // These four macros generate the boilerplate `impl Dispatch<...>` blocks
    // Wayland needs for each global. Without them the server compiles but
    // panics ("no dispatch impl") the moment a client binds a global.
    delegate_compositor,
    delegate_output,
    delegate_seat,
    delegate_shm,
    // Seat machinery (SeatState / Seat / SeatHandler) lives at the top level
    // in Smithay 0.7: `smithay::input`, NOT `smithay::wayland::seat` (that
    // path is private in 0.7).
    input::{SeatHandler, SeatState},
    // These describe the virtual screen clients see. This Mode is the screen
    // resolution and refresh rate. The calloop Mode below controls how the
    // event loop watches a file descriptor.
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::{
        // calloop is the event loop crate Smithay is built on. It is the same
        // idea as winit's event loop, but it also watches file descriptors --
        // which is exactly what a socket needs.
        // `Mode as PollMode`: calloop also has a type called Mode, but it
        // means "how to watch a file" (level vs edge triggered). Renaming it
        // on import is the cheapest way to avoid a name clash.
        calloop::{EventLoop, Interest, Mode as PollMode, PostAction, generic::Generic},
        // wayland_server is the protocol plumbing: Display owns the socket and
        // the set of connected clients.
        wayland_server::{
            Client,
            Display,
            DisplayHandle,
            // Resource is the trait that gives every protocol object its id();
            // we print ids in the frame log so you can tell two clients apart.
            Resource,
            // `Client` = one connected program; `ClientData` = the trait our
            // per-client data must implement to be handed out.
            backend::{ClientData, ClientId, DisconnectReason},
            // WlBuffer: the server-side handle of a pixel buffer a client sent;
            // WlSurface: the protocol object a client creates to hold pixels.
            // wl_shm is the protocol module; we need it for Format below.
            protocol::{wl_buffer::WlBuffer, wl_shm, wl_surface::WlSurface},
        },
    },
    // Transform = rotation/flip of an output; Scale = integer scaling (1x).
    utils::Transform,
    wayland::{
        // BufferHandler is 0.7's "a client destroyed one of its buffers" hook.
        // ShmState::new requires it on the State type, so we must implement it.
        buffer::BufferHandler,
        // with_states reads the surface's committed fields. SurfaceAttributes
        // contains the buffer and frame callbacks. BufferAssignment tells us
        // whether the client attached a buffer or detached its old one.
        compositor::{
            BufferAssignment, CompositorClientState, CompositorHandler, CompositorState,
            SurfaceAttributes, with_states,
        },
        // OutputManagerState owns the wl_output manager machinery.
        output::{OutputHandler, OutputManagerState},
        // ShmState owns the wl_shm global (shared-memory pixel buffers).
        // with_buffer_contents gives temporary access to a client's SHM bytes.
        shm::{BufferData, ShmHandler, ShmState, with_buffer_contents},
        // ListeningSocketSource wraps the Unix socket in something calloop can
        // poll, so "a client connected" arrives as an ordinary event.
        socket::ListeningSocketSource,
    },
};

// One struct that holds every server-side state object.
// Smithay's traits ask for `&mut self` access to these, so they live here
// instead of being local variables in main().
struct State {
    // owns wl_compositor + the surfaces clients create through it
    compositor_state: CompositorState,
    // owns wl_shm + the buffers clients attach
    shm_state: ShmState,
    // owns wl_seat(s)
    seat_state: SeatState<State>,
    // owns wl_output(s) and the xdg-output manager that goes with them
    //
    // `#[allow(dead_code)]`: we never *read* these two fields, we only keep
    // them alive -- and holding them is the whole point (see below). The
    // compiler cannot know that dropping a value destroys the global it
    // backs, so it would warn "never read". This attribute says "intended".
    #[allow(dead_code)]
    output_state: OutputManagerState,
    // Keep the output alive for as long as its wl_output global is advertised.
    #[allow(dead_code)]
    output: Output,
    // Count commits and saved frames for readable log messages.
    commits: u64,
    frames: u32,
    // every client we accepted. The `Client` handle lets us talk to (or kill)
    // one specific client later.
    clients: Vec<Client>,
}

// Per-client data: ONE copy of this is made for every client that connects.
// This stores compositor-related data for one connected client.
//
// `#[derive(Default)]` asks Rust to generate `ClientState::default()` which
// creates the struct with each field's zero value. We call it on connect.
#[derive(Default)]
struct ClientState {
    // the per-client half of the compositor state
    compositor_state: CompositorClientState,
}

// Wiring ClientState into Wayland: the trait's methods are hooks the library
// calls when a client is initialized / disconnects. All of them have default
// (empty) implementations, so this near-empty impl block is enough.
impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}

    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

// ---------------------------------------------------------------------------
// Smithay handler traits.
// These are the hooks Smithay calls when a client does something. Each
// `delegate_*!` below requires its matching handler impl.
// ---------------------------------------------------------------------------

impl CompositorHandler for State {
    // Smithay asks us for our CompositorState; we hand out the field.
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    // For each client, point at THAT client's slice of compositor data.
    // `client.get_data::<T>()` digs the `Arc<ClientState>` we passed to
    // insert_client() back out, downcast to our concrete type. `.unwrap()`
    // is safe: every client gets one on connect, there is no other case.
    // The `<'a>` says the returned reference borrows from the client, not
    // from us, so it stays valid as long as the client does.
    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<ClientState>().unwrap().compositor_state
    }

    // A client calls wl_surface.commit() after attaching a buffer (and/or
    // changing damage, frame callbacks, ...). Wayland has already moved the
    // surface's pending state into current state by the time we get here, so
    // this is the one and only moment we are allowed to read it.
    fn commit(&mut self, surface: &WlSurface) {
        self.commits += 1;

        // Step 1: take the new state out of the surface.
        //   with_states(surface, closure) locks the surface's data and hands
        //   the closure a `&mut` view of it, so we can read AND clear fields.
        //   `cached_state.get::<SurfaceAttributes>()` fetches the cache for
        //   surface attributes, and `.current()` is the committed state.
        //   We *take* the buffer and delta so a later commit that only
        //   changes damage does not re-process the same old buffer -- this is
        //   exactly what the Smithay docs ask a compositor to do.
        let (new_buffer, buffer_delta, frame_callbacks) = with_states(surface, |surface_data| {
            // `mut` because current() needs &mut: taking/draining mutates it.
            let mut cache = surface_data.cached_state.get::<SurfaceAttributes>();
            let attrs = cache.current();

            let new_buffer = attrs.buffer.take();
            let buffer_delta = attrs.buffer_delta.take();
            // Frame callbacks are "tell me when the next frame is ready".
            // We collect them here and answer them below, outside the lock.
            let frame_callbacks = attrs.frame_callbacks.drain(..).collect::<Vec<_>>();
            // We do not use damage yet. Clear it after reading the committed state.
            attrs.damage.clear();

            (new_buffer, buffer_delta, frame_callbacks)
        });

        // Step 2: answer the frame callbacks. A client that waits for one of
        // these would otherwise hang forever. `done(0)` means "now"; a real
        // compositor passes a millisecond timestamp of the frame it drew.
        for callback in frame_callbacks {
            callback.done(0);
        }

        if let Some(delta) = buffer_delta {
            // The attach point: where inside the surface the buffer's
            // top-left corner goes. (0,0) = the common case.
            println!(
                "surface {}: commit with buffer offset ({}, {})",
                surface.id().protocol_id(),
                delta.x,
                delta.y
            );
        }

        // Step 3: if this commit carried a buffer, read its pixels.
        let Some(assignment) = new_buffer else {
            // A commit can update surface state without attaching a new buffer.
            return;
        };

        match assignment {
            // The client called attach(NULL): "I have no pixels any more".
            BufferAssignment::Removed => {
                println!(
                    "surface {}: buffer detached (surface content undefined)",
                    surface.id().protocol_id()
                );
            }
            // The happy path: a pixel buffer arrived.
            BufferAssignment::NewBuffer(buffer) => {
                self.save_buffer_as_ppm(surface, &buffer);
                // Release the buffer: this event tells the client "I am done
                // reading your pixels, you may reuse this memory". Without it
                // a well-behaved client would stall after a few frames.
                buffer.release();
            }
        }
    }
}

impl State {
    // Copy the pixels of one committed buffer out of the client's memory and
    // write them to a PPM file. Everything here is "server side": the client
    // memory is read-only for us.
    fn save_buffer_as_ppm(&mut self, surface: &WlSurface, buffer: &WlBuffer) {
        // Number the files so three commits leave three images behind.
        let frame_number = self.frames;
        self.frames += 1;
        let path = format!("/tmp/round6-frame-{frame_number:03}.ppm");

        // with_buffer_contents locks the buffer's shared memory and calls our
        // closure with three things:
        //   ptr  = a raw pointer to the START of the pool (not to pixel 0!),
        //   len  = how many bytes the pool has,
        //   data = width / height / stride / offset / format of this buffer.
        // The closure returns whatever we want, here a Result.
        let pixels: Result<(usize, usize, Vec<u8>), String> = match with_buffer_contents(
            buffer,
            |pool_ptr: *const u8, pool_len: usize, data: BufferData| {
                // Wayland gives these values as signed integers. Reject
                // invalid values before converting them to usize, which is
                // the unsigned type Rust uses for memory indexes.
                if data.width <= 0 || data.height <= 0 || data.stride <= 0 || data.offset < 0 {
                    return Err("buffer has invalid dimensions, stride, or offset".to_string());
                }
                let width = data.width as usize;
                let height = data.height as usize;
                let stride = data.stride as usize;
                let start = data.offset as usize;

                // wl_shm can carry many pixel formats. We only understand the
                // two 32-bit ones for now; anything else is reported instead
                // of drawing garbage.
                if data.format != wl_shm::Format::Argb8888
                    && data.format != wl_shm::Format::Xrgb8888
                {
                    return Err(format!(
                        "unsupported pixel format {:?} (expected ARGB8888 or XRGB8888)",
                        data.format
                    ));
                }

                // Each pixel uses four bytes. A row must have room for all
                // its pixels, even when the client adds padding at row ends.
                let Some(row_bytes) = width.checked_mul(4) else {
                    return Err("buffer row size is too large".to_string());
                };
                if stride < row_bytes {
                    return Err("buffer stride is smaller than one pixel row".to_string());
                }

                // Check each calculation for overflow before reading memory.
                // An overflowing size could otherwise pass the pool check and
                // make the raw pointer read outside the client's buffer.
                let Some(last_row_offset) = (height - 1).checked_mul(stride) else {
                    return Err("buffer size is too large".to_string());
                };
                let Some(needed) = start
                    .checked_add(last_row_offset)
                    .and_then(|last_row| last_row.checked_add(row_bytes))
                else {
                    return Err("buffer size is too large".to_string());
                };
                if needed > pool_len {
                    return Err(format!(
                        "buffer claims {}x{} but its pool holds only {} bytes",
                        width, height, pool_len
                    ));
                }

                let Some(rgb_size) = width
                    .checked_mul(height)
                    .and_then(|pixels| pixels.checked_mul(3))
                else {
                    return Err("converted image is too large".to_string());
                };
                let mut rgb = Vec::new();
                if let Err(error) = rgb.try_reserve_exact(rgb_size) {
                    return Err(format!("cannot allocate converted image: {error}"));
                }
                for y in 0..height {
                    for x in 0..width {
                        // The earlier size checks guarantee this index stays
                        // inside the shared-memory pool.
                        let offset = start + y * stride + x * 4;

                        // Smithay keeps the shared-memory mapping alive while
                        // this closure runs. We checked the pool bounds above,
                        // then copy the color bytes out without keeping a
                        // pointer after the closure returns.
                        //
                        // These formats store bytes in B, G, R, unused order
                        // on little-endian machines. PPM needs R, G, B.
                        let blue = unsafe { *pool_ptr.add(offset) };
                        let green = unsafe { *pool_ptr.add(offset + 1) };
                        let red = unsafe { *pool_ptr.add(offset + 2) };

                        // PPM wants RGB order, so we reorder while copying.
                        rgb.push(red);
                        rgb.push(green);
                        rgb.push(blue);
                    }
                }

                Ok((width, height, rgb))
            },
        ) {
            // with_buffer_contents itself failed (buffer not from wl_shm,
            // client died, ...): turn the error into a string.
            Err(err) => Err(err.to_string()),
            // The closure ran; it may still have refused the contents.
            Ok(inner) => inner,
        };

        match pixels {
            Err(err) => eprintln!("frame {frame_number}: cannot read buffer: {err}"),
            Ok((width, height, rgb)) => match write_ppm(&path, width, height, &rgb) {
                Ok(()) => println!(
                    "frame {frame_number}: surface {} -> {width}x{height}, wrote {path}",
                    surface.id().protocol_id()
                ),
                Err(err) => eprintln!("frame {frame_number}: cannot write {path}: {err}"),
            },
        }
    }
}

// A PPM ("portable pixmap") file is:
//     P6                 <- magic number: binary RGB
//     <width> <height>   <- one line
//     255                <- max value per channel
//     <raw RGB bytes>    <- width * height * 3 bytes
// That is the whole format. It is why we use it instead of pulling in a
// PNG library just to look at a test frame.
fn write_ppm(path: &str, width: usize, height: usize, rgb: &[u8]) -> std::io::Result<()> {
    let mut file = File::create(path)?;
    write!(file, "P6\n{width} {height}\n255\n")?;
    file.write_all(rgb)
}

impl ShmHandler for State {
    // Same pattern: Smithay needs the ShmState object. Note `&self` (shared
    // borrow) -- 0.7 wants exactly this signature.
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl BufferHandler for State {
    // "The client destroyed a buffer". We do not keep buffer references
    // between commits (we copy pixels and release immediately), so there is
    // nothing to clean up because pixels are copied during each commit.
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

impl SeatHandler for State {
    // The three focus types say WHAT a pointer/keyboard/touch can point at.
    // We only have surfaces, so all three are WlSurface.
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    // Smithay asks us for the seat state; we hand out the field.
    fn seat_state(&mut self) -> &mut SeatState<State> {
        &mut self.seat_state
    }
}

impl OutputHandler for State {
    // Smithay calls this handler when a client binds the output. The default
    // implementation is enough because this server needs no extra action.
}

// Plug `State` into each global's dispatch machinery.
delegate_compositor!(State);
delegate_shm!(State);
delegate_seat!(State);
delegate_output!(State);

// ---------------------------------------------------------------------------
// main: build the display, create the socket, then run the event loop.
// ---------------------------------------------------------------------------

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The Display is the Wayland "server" object: it owns the socket, the
    // client list and the protocol objects.
    // The type parameter says which struct receives the events.
    let mut display: Display<State> = Display::new()?;

    // handle() is a cheap clone-able handle used to create globals before the
    // display is moved into the event loop.
    let display_handle: DisplayHandle = display.handle();

    // Create each global. The `::<State>` turbofish tells Smithay which
    // State type will receive the resulting events -- it cannot infer it.
    // Starting the global immediately makes it visible in wayland-info.
    let compositor_state = CompositorState::new::<State>(&display_handle);
    // The `vec![]` is the list of extra pixel formats to advertise. Empty means
    // "only the default formats", which includes the 8888 ones we handle.
    let shm_state = ShmState::new::<State>(&display_handle, vec![]);
    // SeatState is not a global by itself: new_wl_seat() below is what creates
    // the actual wl_seat global clients can bind.
    let mut seat_state = SeatState::new();
    let _seat = seat_state.new_wl_seat(&display_handle, "seat-0");
    // The xdg-output manager must exist before outputs are added: it watches
    // for new wl_outputs and advertises a zxdg_output_v1 for each of them.
    let output_state = OutputManagerState::new_with_xdg_output::<State>(&display_handle);

    // Describe the virtual monitor. Physical size is in millimetres.
    let output = Output::new(
        "round6-screen".to_string(),
        PhysicalProperties {
            size: (320, 180).into(),
            subpixel: Subpixel::Unknown,
            make: "round6".to_string(),
            model: "virtual".to_string(),
        },
    );

    // Advertising the output to clients. The returned GlobalId can be kept to
    // destroy the global later ("monitor unplugged"); we never unplug, so the
    // value is simply dropped.
    let _output_global = output.create_global::<State>(&display_handle);

    // The mode is the resolution + refresh rate, in millihertz:
    // 60_000 mHz = 60 Hz. `Mode` has public fields, there is no Mode::new.
    let screen_mode = Mode {
        size: (1280, 720).into(),
        refresh: 60_000,
    };

    // Tell the output (and every client that bound it) about the mode, the
    // rotation (none), the scale (1x) and the position on the virtual desktop
    // ((0,0) -- our only screen starts at the origin).
    output.change_current_state(
        Some(screen_mode),
        Some(Transform::Normal),
        Some(Scale::Integer(1)),
        Some((0, 0).into()),
    );
    // "Preferred" is what a client should pick if it can choose freely.
    output.set_preferred(screen_mode);

    let mut state = State {
        compositor_state,
        shm_state,
        seat_state,
        output_state,
        // give the screen to the State so it stays alive for the whole run
        output,
        commits: 0,
        frames: 0,
        // no clients yet
        clients: Vec::new(),
    };

    // calloop's event loop. Everything below is "watch this, run that
    // callback when it fires".
    let mut event_loop: EventLoop<State> = EventLoop::try_new()?;
    let loop_handle = event_loop.handle();

    // The socket. new_auto() picks the next free name (wayland-1, wayland-2...)
    // inside $XDG_RUNTIME_DIR, exactly like a real compositor does.
    let socket_source = ListeningSocketSource::new_auto()?;
    // Print the socket name so the user can point clients at it.
    println!(
        "listening on {}",
        socket_source.socket_name().to_string_lossy()
    );
    println!("screen: 1280x720 @ 60 Hz, frames go to /tmp/round6-frame-NNN.ppm");

    // The closure below needs its own copy of the handle. DisplayHandle is
    // `Clone` (it is just a reference into the Display), so cloning is the
    // cheap way to give the closure one. It is `mut` because insert_client()
    // registers the client inside the handle's shared state.
    let mut socket_display_handle = display_handle.clone();

    // Watch the socket: when a client connects we get a UnixStream.
    // The closure gets `&mut State`, so we can store per-client data.
    // Calloop 0.14 callbacks return whatever the source's `Ret` type says;
    // for the socket source that is just `()`, so the closure returns nothing.
    let _socket_token =
        loop_handle.insert_source(socket_source, move |client_stream, _, state| {
            // insert_client registers the connection with the Display. The
            // second argument is the per-client data we invented above; this
            // exact Arc is what client.get_data::<ClientState>() finds later.
            match socket_display_handle
                .insert_client(client_stream, Arc::new(ClientState::default()))
            {
                Ok(client) => {
                    println!("client connected");
                    // remember who is connected
                    state.clients.push(client);
                }
                Err(err) => {
                    // accept failed (client hung up mid-handshake); keep serving
                    eprintln!("failed to accept client: {err}");
                }
            }
        })?;

    // Watch the Display's own file descriptor. Wayland messages from clients
    // arrive here; dispatch_clients() routes them to the handler traits above.
    // poll_fd() lends us the fd (a BorrowedFd, tied to the display's borrow);
    // try_clone_to_owned() duplicates it into an OwnedFd we can own, so the
    // borrow is released and `display` is free to move into the closure below.
    let display_fd: OwnedFd = display.backend().poll_fd().try_clone_to_owned()?;
    let _fd_token = loop_handle.insert_source(
        Generic::new(display_fd, Interest::READ, PollMode::Level),
        move |_, _, state| {
            // serve every pending request from every connected client
            display.dispatch_clients(state)?;
            // also flush anything we queued back to the clients
            display.flush_clients()?;
            Ok(PostAction::Continue)
        },
    )?;

    // Run the server until it is interrupted with Ctrl+C.
    event_loop.run(None, &mut state, |_state| {})?;

    Ok(())
}
