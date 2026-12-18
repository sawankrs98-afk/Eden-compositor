use smithay::{
    backend::input::{Axis, AxisSource, ButtonState, KeyState},
    delegate_data_device, delegate_xdg_shell,
    input::{
        Seat,
        keyboard::FilterResult,
        pointer::{AxisFrame, ButtonEvent, MotionEvent},
    },
    reexports::wayland_server::{Resource, protocol::wl_seat::WlSeat},
    utils::{SERIAL_COUNTER, Serial},
    wayland::{
        selection::{
            SelectionHandler,
            data_device::{
                ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
                set_data_device_focus,
            },
        },
        shell::xdg::{
            PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
        },
    },
};
use std::sync::Arc;
use std::time::Instant;
use wayland_protocols::xdg::shell::server::xdg_toplevel;

use smithay::{
    delegate_compositor, delegate_output, delegate_seat, delegate_shm,
    input::{SeatHandler, SeatState},
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::wayland_server::{
        Client, Display, DisplayHandle,
        backend::{ClientData, ClientId, DisconnectReason},
        protocol::{wl_buffer::WlBuffer, wl_shm, wl_surface::WlSurface},
    },
    utils::Transform,
    wayland::{
        buffer::BufferHandler,
        compositor::{
            BufferAssignment, CompositorClientState, CompositorHandler, CompositorState,
            SurfaceAttributes, with_states,
        },
        output::{OutputHandler, OutputManagerState},
        shm::{BufferData, ShmHandler, ShmState, with_buffer_contents},
    },
};

use crate::compositor::{Change, Frame};
use smithay::reexports::wayland_server::ListeningSocket;

pub struct Server {
    socket: ListeningSocket,
    display: Display<State>,
    state: State,
}

struct State {
    shell: XdgShellState,
    seat: Seat<State>,
    data: DataDeviceState,
    start: Instant,
    compositor_state: CompositorState,
    shm_state: ShmState,
    seat_state: SeatState<State>,
    #[allow(dead_code)]
    output_state: OutputManagerState,
    output: Output,
    changes: Vec<Change>,
}

#[derive(Default)]
struct ClientState {
    compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, reason: DisconnectReason) {
        eprintln!("Eden: client disconnected: {reason:?}");
    }
}

impl XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.shell
    }

    fn new_toplevel(&mut self, _: ToplevelSurface) {}

    fn new_popup(&mut self, popup: PopupSurface, _: PositionerState) {
        popup.send_popup_done();
    }
    fn grab(&mut self, _: PopupSurface, _: WlSeat, _: Serial) {}
    fn reposition_request(&mut self, popup: PopupSurface, _: PositionerState, _: u32) {
        popup.send_popup_done();
    }
    fn toplevel_destroyed(&mut self, top: ToplevelSurface) {
        self.destroyed(top.wl_surface());
    }
}

impl SelectionHandler for State {
    type SelectionUserData = ();
}
impl DataDeviceHandler for State {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data
    }
}
impl ClientDndGrabHandler for State {}
impl ServerDndGrabHandler for State {
    fn send(&mut self, _: String, _: std::os::fd::OwnedFd, _: Seat<Self>) {}
}
delegate_xdg_shell!(State);
delegate_data_device!(State);

impl CompositorHandler for State {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }
    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<ClientState>().unwrap().compositor_state
    }
    fn commit(&mut self, surface: &WlSurface) {
        let buffer = with_states(surface, |data| {
            let mut cache = data.cached_state.get::<SurfaceAttributes>();
            let attrs = cache.current();
            attrs.damage.clear();
            attrs.buffer_delta.take();
            for callback in attrs.frame_callbacks.drain(..) {
                callback.done(self.start.elapsed().as_millis() as u32);
            }
            attrs.buffer.take()
        });
        let top = self
            .shell
            .toplevel_surfaces()
            .iter()
            .find(|t| t.wl_surface() == surface);
        let Some(top) = top else {
            if let Some(BufferAssignment::NewBuffer(buffer)) = buffer {
                buffer.release();
            }
            return;
        };
        if !top.is_initial_configure_sent() {
            eprintln!("Eden: sending initial XDG configure");
            top.send_configure();
        }
        match buffer {
            Some(BufferAssignment::NewBuffer(buffer)) => {
                match read_frame(&buffer) {
                    Ok(frame) => {
                        self.output.enter(surface);
                        self.changes.push(Change::Show(surface.clone(), frame));
                    }
                    Err(err) => eprintln!("{err}"),
                }
                buffer.release();
            }
            Some(BufferAssignment::Removed) => {
                top.reset_initial_configure_sent();
                self.destroyed(surface);
            }
            None => {}
        }
    }
    fn destroyed(&mut self, surface: &WlSurface) {
        self.output.leave(surface);
        self.changes.push(Change::Remove(surface.clone()));
    }
}

fn read_frame(buffer: &WlBuffer) -> Result<Frame, String> {
    match with_buffer_contents(
        buffer,
        |pool_ptr: *const u8, pool_len: usize, data: BufferData| unsafe {
            copy_frame(pool_ptr, pool_len, data)
        },
    ) {
        Err(err) => Err(err.to_string()),
        Ok(frame) => frame,
    }
}

unsafe fn copy_frame(
    pool_ptr: *const u8,
    pool_len: usize,
    data: BufferData,
) -> Result<Frame, String> {
    if data.width <= 0 || data.height <= 0 || data.stride <= 0 || data.offset < 0 {
        return Err("buffer has invalid dimensions, stride, or offset".to_string());
    }
    let width = data.width as usize;
    let height = data.height as usize;
    let stride = data.stride as usize;
    let start = data.offset as usize;
    if data.format != wl_shm::Format::Argb8888 && data.format != wl_shm::Format::Xrgb8888 {
        return Err(format!(
            "unsupported pixel format {:?} (expected ARGB8888 or XRGB8888)",
            data.format
        ));
    }
    let Some(row_bytes) = width.checked_mul(4) else {
        return Err("buffer row size is too large".to_string());
    };
    if stride < row_bytes {
        return Err("buffer stride is smaller than one pixel row".to_string());
    }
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
    if width > 4096 || height > 4096 {
        return Err("frame too large".into());
    }
    let mut pixels = Vec::with_capacity(width * height);
    for y in 0..height {
        for x in 0..width {
            let offset = start + y * stride + x * 4;
            // The last row and stride checks above cover all four bytes.
            let mut pixel = unsafe { pool_ptr.add(offset).cast::<u32>().read_unaligned() };
            if data.format == wl_shm::Format::Xrgb8888 {
                pixel |= 0xff000000;
            }
            pixels.push(pixel);
        }
    }
    Ok(Frame {
        width,
        height,
        pixels,
    })
}

impl ShmHandler for State {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl BufferHandler for State {
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

impl SeatHandler for State {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;
    fn seat_state(&mut self) -> &mut SeatState<State> {
        &mut self.seat_state
    }
}

impl OutputHandler for State {}

delegate_compositor!(State);
delegate_shm!(State);
delegate_seat!(State);
delegate_output!(State);

fn setup() -> Result<(Display<State>, State), Box<dyn std::error::Error>> {
    let display: Display<State> = Display::new()?;
    let display_handle: DisplayHandle = display.handle();
    let compositor_state = CompositorState::new::<State>(&display_handle);
    let shm_state = ShmState::new::<State>(&display_handle, vec![]);
    let mut seat_state = SeatState::new();
    let mut seat = seat_state.new_wl_seat(&display_handle, "seat-0");
    seat.add_keyboard(Default::default(), 400, 30)?;
    seat.add_pointer();
    let output_state = OutputManagerState::new_with_xdg_output::<State>(&display_handle);
    let output = Output::new(
        "eden-screen".to_string(),
        PhysicalProperties {
            size: (320, 180).into(),
            subpixel: Subpixel::Unknown,
            make: "eden".to_string(),
            model: "virtual".to_string(),
        },
    );
    let _output_global = output.create_global::<State>(&display_handle);
    let screen_mode = Mode {
        size: (1280, 720).into(),
        refresh: 60_000,
    };
    output.change_current_state(
        Some(screen_mode),
        Some(Transform::Normal),
        Some(Scale::Integer(1)),
        Some((0, 0).into()),
    );
    output.set_preferred(screen_mode);
    let state = State {
        shell: XdgShellState::new::<State>(&display_handle),
        data: DataDeviceState::new::<State>(&display_handle),
        seat,
        start: Instant::now(),
        compositor_state,
        shm_state,
        seat_state,
        output_state,
        output,
        changes: Vec::new(),
    };
    Ok((display, state))
}

impl Server {
    pub fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let (display, state) = setup()?;
        let socket = ListeningSocket::bind_auto("eden", 0..32)?;
        let name = socket.socket_name().unwrap().to_string_lossy();
        println!("Eden listening on {name}. Alt+Enter opens foot. Alt+drag moves a window.");
        Ok(Self {
            display,
            state,
            socket,
        })
    }

    pub fn terminal(&self) -> std::io::Result<std::process::Child> {
        std::process::Command::new("foot")
            .env("WAYLAND_DISPLAY", self.socket.socket_name().unwrap())
            .env_remove("WAYLAND_SOCKET")
            .args(["-o", "csd.preferred=none", "-W", "72x22"])
            .spawn()
    }

    pub fn focus(&mut self, surface: Option<WlSurface>) {
        let keyboard = self.state.seat.get_keyboard().unwrap();
        if keyboard.current_focus() == surface {
            return;
        }
        for top in self.state.shell.toplevel_surfaces() {
            if !top.is_initial_configure_sent() {
                continue;
            }
            top.with_pending_state(|state| {
                if Some(top.wl_surface()) == surface.as_ref() {
                    state.states.set(xdg_toplevel::State::Activated);
                } else {
                    state.states.unset(xdg_toplevel::State::Activated);
                }
            });
            top.send_pending_configure();
        }
        let client = surface.as_ref().and_then(|s| s.client());
        set_data_device_focus(&self.display.handle(), &self.state.seat, client);
        keyboard.set_focus(&mut self.state, surface, SERIAL_COUNTER.next_serial());
    }

    pub fn close_all(&self) {
        for top in self.state.shell.toplevel_surfaces() {
            top.send_close();
        }
    }

    pub fn close(&self, surface: &WlSurface) {
        for top in self.state.shell.toplevel_surfaces() {
            if top.wl_surface() == surface {
                top.send_close();
            }
        }
    }

    pub fn key(&mut self, code: u32, pressed: bool) {
        let time = self.state.start.elapsed().as_millis() as u32;
        let key = if pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        let keyboard = self.state.seat.get_keyboard().unwrap();
        keyboard.input::<(), _>(
            &mut self.state,
            (code + 8).into(),
            key,
            SERIAL_COUNTER.next_serial(),
            time,
            |_, _, _| FilterResult::Forward,
        );
    }

    pub fn motion(&mut self, x: f64, y: f64, target: Option<(WlSurface, f64, f64)>) {
        let pointer = self.state.seat.get_pointer().unwrap();
        let focus = target.map(|(surface, left, top)| (surface, (left, top).into()));
        let event = MotionEvent {
            location: (x, y).into(),
            serial: SERIAL_COUNTER.next_serial(),
            time: self.state.start.elapsed().as_millis() as u32,
        };
        pointer.motion(&mut self.state, focus, &event);
        pointer.frame(&mut self.state);
    }

    pub fn scroll(&mut self, distance: f64, steps: Option<i32>) {
        let pointer = self.state.seat.get_pointer().unwrap();
        let time = self.state.start.elapsed().as_millis() as u32;
        let mut frame = AxisFrame::new(time).value(Axis::Vertical, distance);
        if let Some(steps) = steps {
            frame = frame.source(AxisSource::Wheel).v120(Axis::Vertical, steps);
        } else {
            frame = frame.source(AxisSource::Continuous);
        }
        pointer.axis(&mut self.state, frame);
        pointer.frame(&mut self.state);
    }

    pub fn button(&mut self, button: u32, pressed: bool) {
        let pointer = self.state.seat.get_pointer().unwrap();
        let event = ButtonEvent {
            button,
            serial: SERIAL_COUNTER.next_serial(),
            time: self.state.start.elapsed().as_millis() as u32,
            state: if pressed {
                ButtonState::Pressed
            } else {
                ButtonState::Released
            },
        };
        pointer.button(&mut self.state, &event);
        pointer.frame(&mut self.state);
    }

    pub fn start_demo(&self) -> Result<(), Box<dyn std::error::Error>> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or("Missing XDG_RUNTIME_DIR")?;
        let name = self
            .socket
            .socket_name()
            .ok_or("Missing Eden socket name")?;
        let path = std::path::PathBuf::from(runtime).join(name);
        let stream = std::os::unix::net::UnixStream::connect(path)?;
        let conn = wayland_client::Connection::from_socket(stream)?;
        std::thread::spawn(move || {
            if let Err(err) = crate::demo::run(conn, 60, 300) {
                eprintln!("Demo client stopped: {err}");
            }
        });
        Ok(())
    }

    pub fn update(&mut self) -> std::io::Result<Vec<Change>> {
        if let Some(stream) = self.socket.accept()? {
            self.display
                .handle()
                .insert_client(stream, Arc::new(ClientState::default()))?;
        }
        self.display.dispatch_clients(&mut self.state)?;
        self.display.flush_clients()?;
        Ok(std::mem::take(&mut self.state.changes))
    }
}

#[cfg(test)]
pub fn test_client(mut apply: impl FnMut(Change)) {
    use std::os::unix::net::UnixStream;
    use std::time::{Duration, Instant};
    let (mut display, mut state) = setup().unwrap();
    let (server, client) = UnixStream::pair().unwrap();
    server.set_nonblocking(true).unwrap();
    display
        .handle()
        .insert_client(server, Arc::new(ClientState::default()))
        .unwrap();

    let thread = std::thread::spawn(move || {
        let conn = wayland_client::Connection::from_socket(client).unwrap();
        crate::demo::run(conn, 3, 0).unwrap();
    });

    let start = Instant::now();
    while !thread.is_finished() {
        assert!(start.elapsed() < Duration::from_secs(5));
        display.dispatch_clients(&mut state).unwrap();
        display.flush_clients().unwrap();
        for change in state.changes.drain(..) {
            apply(change);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    thread.join().unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{compositor::Rect, demo, render};

    fn decode(bytes: &[u8], stride: i32) -> Result<Frame, String> {
        let data = BufferData {
            offset: 0,
            width: 320,
            height: 200,
            stride,
            format: wl_shm::Format::Xrgb8888,
        };
        unsafe { copy_frame(bytes.as_ptr(), bytes.len(), data) }
    }

    #[test]
    fn moving_square() {
        let mut pixels = vec![0; 480 * 300];
        for i in 0..3 {
            let bytes = demo::draw_frame(i);
            let rect = Rect::new(0, None, decode(&bytes, 1280).unwrap());
            render::draw(&mut pixels, 480, std::slice::from_ref(&rect), Some(0));
            assert_eq!(pixels[160 * 480 + 90 + i as usize * 110], 0xffc828);
            assert_eq!(pixels[60 * 480 + 60], 0xffffff);
        }
    }

    #[test]
    fn bad_buffer() {
        let bytes = demo::draw_frame(0);
        assert!(decode(&bytes, 1279).is_err());
        assert!(decode(&bytes[1..], 1280).is_err());
    }
}

#[test]
fn seat_is_ready() {
    let (_display, state) = setup().unwrap();
    assert!(state.seat.get_keyboard().is_some());
    assert!(state.seat.get_pointer().is_some());
    assert!(state.shell.toplevel_surfaces().is_empty());
}
