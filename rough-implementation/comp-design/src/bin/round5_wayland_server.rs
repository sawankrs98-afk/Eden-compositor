// This program is a small Wayland server. A Wayland client (for example,
// wayland-info) connects to it and asks which protocol features it supports.
// Those advertised features are called globals. This server advertises:
//
//   wl_compositor          -> clients can create surfaces
//   wl_subcompositor       -> clients can make child surfaces
//   wl_shm                 -> clients can send pixel buffers in shared memory
//   wl_seat                -> clients can find the input-device seat
//   zxdg_output_manager_v1 -> clients can ask for output-position information
//
// Advertising a feature only means the server recognizes that protocol object.
// This program does not yet draw client surfaces or provide a real screen.
//
// Run with: cargo run --bin round5_wayland_server
// Then, in another terminal, use the socket name printed by this program:
// WAYLAND_DISPLAY=wayland-1 wayland-info
// WAYLAND_DISPLAY tells the client which Wayland server to contact. Without
// it, the client would usually connect to your normal desktop instead.

// Arc lets multiple parts of the server share ownership of one value. The
// Wayland library requires client data to be supplied inside an Arc.
use std::sync::Arc;
// OwnedFd is an owned handle to an operating-system file descriptor. We make
// an owned copy so calloop can watch it without borrowing Display forever.
use std::os::fd::OwnedFd;

use smithay::{
    // These macros connect protocol requests to the handler traits below.
    delegate_compositor,
    delegate_output,
    delegate_seat,
    delegate_shm,
    // SeatState tracks input seats. SeatHandler lets this server provide it.
    input::{SeatHandler, SeatState},
    reexports::{
        // calloop runs callbacks when something happens, including when a
        // socket or file descriptor becomes ready to read.
        calloop::{EventLoop, Interest, Mode, PostAction, generic::Generic},
        // Display manages the Wayland protocol and connected clients.
        wayland_server::{
            Client,
            Display,
            DisplayHandle,
            // Client represents one connected program. ClientData is the
            // required trait for information stored for each program.
            backend::{ClientData, ClientId, DisconnectReason},
            // These are Rust handles for their matching Wayland protocol objects.
            protocol::{wl_buffer::WlBuffer, wl_surface::WlSurface},
        },
    },
    wayland::{
        // BufferHandler receives a callback when a client destroys a buffer.
        buffer::BufferHandler,
        // CompositorState tracks the compositor global and client surfaces.
        compositor::{CompositorClientState, CompositorHandler, CompositorState},
        // OutputManagerState tracks output-related protocol objects.
        output::{OutputHandler, OutputManagerState},
        // ShmState handles the shared-memory buffer protocol.
        shm::{ShmHandler, ShmState},
        // This makes the listening socket a source calloop can watch.
        socket::ListeningSocketSource,
    },
};

// State is the server's collection of long-lived data. Smithay's callbacks
// receive this value, so they can access or update the relevant fields.
struct State {
    // Tracks the compositor protocol and surfaces created by clients.
    compositor_state: CompositorState,
    // Handles shared-memory buffers sent by clients.
    shm_state: ShmState,
    // Tracks input seats. This example creates one seat in main().
    seat_state: SeatState<State>,
    // Tracks output protocol objects.
    #[allow(dead_code)]
    output_state: OutputManagerState,
    // Handles for clients that connected. We keep these so State can refer
    // to each client later; Display manages their actual connections.
    clients: Vec<Client>,
}

// Each connection gets its own ClientState. Smithay can give this data back
// to callbacks handling messages from that particular client.
// Derive(Default) lets us create the initial value with ClientState::default().
#[derive(Default)]
struct ClientState {
    // Compositor information belonging to this one client.
    compositor_state: CompositorClientState,
}

// The library calls these methods when a connection starts or ends. We do not
// need extra work at either moment yet, so their bodies are empty.
impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}

    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

// Handler traits are callbacks: Smithay calls these methods when a client
// uses the related protocol. The delegate macros below connect messages to
// these implementations.

impl CompositorHandler for State {
    // Return the compositor data stored in State.
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    // Return compositor data for the specific client sending a request.
    // get_data::<ClientState>() retrieves the data attached when we accepted
    // this client. unwrap() is used because every accepted client gets that
    // data in the socket callback below.
    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<ClientState>().unwrap().compositor_state
    }

    // A commit means the client submitted updated surface state. We do not
    // process surface updates here yet, so this callback is empty.
    fn commit(&mut self, _surface: &WlSurface) {
        // This server does not render or process surface changes yet.
    }
}

impl ShmHandler for State {
    // Give Smithay access to the shared-memory handler stored in State.
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl BufferHandler for State {
    // Called if a client destroys a buffer. We keep no buffer-specific data
    // yet, so there is nothing for this callback to clean up.
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

impl SeatHandler for State {
    // Focus says which object receives input. Wayland sends input to surfaces,
    // so all three associated types are WlSurface.
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    // Return the seat information stored in State.
    fn seat_state(&mut self) -> &mut SeatState<State> {
        &mut self.seat_state
    }

    // Other SeatHandler callbacks have defaults, so this server does not need
    // to define them yet.
}

impl OutputHandler for State {
    // Smithay requires this handler for output management. Its callback has a
    // default implementation, so there is nothing to add here yet.
}

// Connect the handler implementations above to their Wayland protocols.
delegate_compositor!(State);
delegate_shm!(State);
delegate_seat!(State);
delegate_output!(State);

// Build the Wayland server, then run the event loop that keeps it responsive.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Display is Smithay's main server object. It tracks clients and protocol
    // objects. <State> tells it which type stores our server data.
    let mut display: Display<State> = Display::new()?;

    // Keep a handle so we can register protocol features and accept clients.
    let display_handle: DisplayHandle = display.handle();

    // Register the compositor protocol so clients can discover and bind it.
    // ::<State> tells Smithay which type handles its requests.
    let compositor_state = CompositorState::new::<State>(&display_handle);
    // The empty list means we are not adding optional pixel formats.
    let shm_state = ShmState::new::<State>(&display_handle, vec![]);
    // SeatState tracks seats; new_wl_seat creates one clients can discover.
    let mut seat_state = SeatState::new();
    let _seat = seat_state.new_wl_seat(&display_handle, "seat-0");
    // Register the output metadata manager so clients can discover it.
    let output_state = OutputManagerState::new_with_xdg_output::<State>(&display_handle);

    let mut state = State {
        compositor_state,
        shm_state,
        seat_state,
        output_state,
        // Connections are added here when programs connect below.
        clients: Vec::new(),
    };

    // The event loop waits for events and runs the matching callback.
    let mut event_loop: EventLoop<State> = EventLoop::try_new()?;
    let loop_handle = event_loop.handle();

    // Create a listening Unix socket that clients use to connect. new_auto()
    // chooses a free Wayland socket name in the runtime directory.
    let socket_source = ListeningSocketSource::new_auto()?;
    // Show the socket name; clients need it to choose this server.
    println!(
        "listening on {}",
        socket_source.socket_name().to_string_lossy()
    );

    // The connection callback needs a handle it can use to register clients.
    // Clone shares access to the same Display; mut is needed by insert_client.
    let mut socket_display_handle = display_handle.clone();

    // When a program connects, calloop runs this closure with its stream.
    // We register the connection with Display and save its Client handle.
    let _socket_token =
        loop_handle.insert_source(socket_source, move |client_stream, _, state| {
            // Register the connection and attach its own ClientState. Handler
            // callbacks can later retrieve this data from the Client handle.
            match socket_display_handle
                .insert_client(client_stream, Arc::new(ClientState::default()))
            {
                Ok(client) => {
                    println!("client connected");
                    // Keep the handle so State can refer to this client later.
                    state.clients.push(client);
                }
                Err(err) => {
                    // This connection failed, but the server can accept others.
                    eprintln!("failed to accept client: {err}");
                }
            }
        })?;

    // Wayland messages arrive through Display's file descriptor. Make an owned
    // copy so calloop can watch it without borrowing Display for its lifetime.
    let display_fd: OwnedFd = display.backend().poll_fd().try_clone_to_owned()?;
    let _fd_token = loop_handle.insert_source(
        Generic::new(display_fd, Interest::READ, Mode::Level),
        move |_, _, state| {
            // Read waiting client messages and call the matching handlers.
            display.dispatch_clients(state)?;
            // Send replies or events that the server has queued for clients.
            display.flush_clients()?;
            Ok(PostAction::Continue)
        },
    )?;

    // Keep waiting for socket and client events. Each event runs its callback;
    // this program continues until it is stopped, for example with Ctrl+C.
    event_loop.run(None, &mut state, |_state| {})?;

    Ok(())
}
