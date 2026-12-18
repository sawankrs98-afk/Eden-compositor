use core::error;
use smithay::{
    delegate_compositor, delegate_output, delegate_seat, delegate_shm,
    input::{SeatHandler, SeatState},
    reexports::{
        calloop::{EventLoop, Interest, Mode, PostAction, generic::Generic},
        wayland_server::{
            Client, Display, DisplayHandle,
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::{wl_buffer::WlBuffer, wl_surface::WlSurface},
        },
    },
    wayland::{
        buffer::BufferHandler,
        compositor::{CompositorClientState, CompositorHandler, CompositorState},
        output::{OutputHandler, OutputManagerState},
        shm::{ShmHandler, ShmState},
        socket::ListeningSocketSource,
    },
};
use std::os::fd::OwnedFd;
use std::sync::Arc;

struct State {
    //wl_compositor and also the surfaces clients draw through
    compositor_state: CompositorState,
    // owns wl_shm and the buffers clients attach
    shm_state: ShmState,
    // owns wl_seat
    seat_state: SeatState<State>,

    #[allow(dead_code)]
    output_state: OutputManagerState,

    clients: Vec<Client>,
}

#[derive(Default)]
struct ClientState {
    compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

impl CompositorHandler for State {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<ClientState>().unwrap().compositor_state
    }

    // what happens when the client calls commit on our window...
    fn commit(&mut self, surface: &WlSurface) {}
}

impl ShmHandler for State {
    // give smithay access to the memory
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl BufferHandler for State {
    // we dont create any buffer yet so nothing done
    fn buffer_destroyed(
        &mut self,
        buffer: &smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer,
    ) {
    }
}

impl SeatHandler for State {
    // focus says which object recives input
    // wayalnd sends inputs to surfaces
    // so all are WlSurface
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }
}

impl OutputHandler for State {
    // smithay needs this for output management,
    // it has a default implementation so nothing is needed here yet
}

// connecting the handler implementation above to the wayland protocols
delegate_compositor!(State);
delegate_output!(State);
delegate_seat!(State);
delegate_shm!(State);

// building the wayland server
fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Display is smithays main server object
    // tracks the protocol and client requests
    // State tells the type the Display object is
    let mut display: Display<State> = Display::new()?;

    // handle to register protocol features and also accept client requests
    let mut displayHandle: DisplayHandle = display.handle();

    // the compositor state protocol
    let compositor_state = CompositorState::new::<State>(&displayHandle);

    // the shm protocol
    let shm_state = ShmState::new::<State>(&displayHandle, vec![]);

    // seats state
    let mut seat_state = SeatState::new();
    let _seat = seat_state.new_wl_seat(&displayHandle, "seat-0");
    let output_state = OutputManagerState::new_with_xdg_output::<State>(&displayHandle);

    let mut state = State {
        compositor_state,
        shm_state,
        seat_state,
        output_state,
        clients: Vec::new(),
    };

    let mut event_loop: EventLoop<State> = EventLoop::try_new()?;
    let event_loop_handle = event_loop.handle();

    let socket_source = ListeningSocketSource::new_auto()?;

    println!(
        "Listening to {}",
        socket_source.socket_name().to_string_lossy()
    );

    let mut socket_display_handle = displayHandle.clone();

    // when a program connects this will run
    // we register the connection with the display and save the client handle

    // first register the client stream
    let _socket_token =
        event_loop_handle.insert_source(socket_source, move |client_stream, _, state| {
            // register the ClientState to the socket display handle
            // attach its own ClientState
            match socket_display_handle
                .insert_client(client_stream, Arc::new(ClientState::default()))
            {
                Ok(client) => {
                    println!("Client connected");
                    state.clients.push(client);
                }
                Err(err) => {
                    eprintln!(
                        "Failed to connect the client to the display handle due to the error {err}"
                    );
                }
            }
        })?;

    // wayland messages arrive throught the display's fd...
    // copy so calloop can watch it without borrowing the display

    let display_fd = display.backend().poll_fd().try_clone_to_owned()?;
    let _fd_token = event_loop_handle.insert_source(
        Generic::new(display_fd, Interest::READ, Mode::Level), 
        move|_, _, state| {
            // read the poll and dispatch client matching the handler
            display.dispatch_clients(state)?;
            // flush cuz client call queued
            display.flush_clients()?;
            Ok(PostAction::Continue)
        },
    )?;

    event_loop.run(None, &mut state, |_state | {})?;

    Ok(())
}
