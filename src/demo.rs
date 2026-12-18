use std::fs::OpenOptions;

use std::io::Write;

use std::os::fd::AsFd;

use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_registry::WlRegistry,
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};

const WIDTH: i32 = 320;
const HEIGHT: i32 = 200;

const STRIDE: i32 = WIDTH * 4;

const POOL_SIZE: i32 = STRIDE * HEIGHT;

use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

#[derive(Default)]
struct ClientState {
    ready: bool,
    closed: bool,
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for ClientState {
    fn event(
        _: &mut Self,
        base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}
impl Dispatch<xdg_surface::XdgSurface, ()> for ClientState {
    fn event(
        state: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            state.ready = true;
        }
    }
}
impl Dispatch<xdg_toplevel::XdgToplevel, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Close = event {
            state.closed = true;
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for ClientState {
    fn event(
        _state: &mut ClientState,
        _proxy: &WlRegistry,
        _event: <WlRegistry as Proxy>::Event,
        _data: &GlobalListContents,
        _conn: &Connection,
        _qhandle: &QueueHandle<ClientState>,
    ) {
    }
}

macro_rules! ignore_events {
    ($interface:ty) => {
        impl Dispatch<$interface, ()> for ClientState {
            fn event(
                _state: &mut ClientState,
                _proxy: &$interface,
                _event: <$interface as Proxy>::Event,
                _data: &(),
                _conn: &Connection,
                _qhandle: &QueueHandle<ClientState>,
            ) {
            }
        }
    };
}

ignore_events!(WlCompositor);
ignore_events!(WlShm);
ignore_events!(WlSurface);
ignore_events!(WlShmPool);
ignore_events!(WlBuffer);

pub fn run(conn: Connection, count: u32, delay: u64) -> Result<(), Box<dyn std::error::Error>> {
    let (globals, mut event_queue) = registry_queue_init::<ClientState>(&conn)?;
    let qh = event_queue.handle();
    let compositor: WlCompositor = globals.bind(&qh, 1..=5, ())?;
    let shm: WlShm = globals.bind(&qh, 1..=1, ())?;
    let surface = compositor.create_surface(&qh, ());
    let mut state = ClientState::default();
    let shell: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=1, ())?;
    let xdg = shell.get_xdg_surface(&surface, &qh, ());
    let top = xdg.get_toplevel(&qh, ());
    top.set_title("Eden demo".into());
    surface.commit();
    while !state.ready && !state.closed {
        event_queue.blocking_dispatch(&mut state)?;
    }

    for frame in 0..count {
        if state.closed {
            break;
        }
        let pixels = draw_frame(frame);
        let path = format!("eden-{}-{frame}.shm", std::process::id());
        let path = std::env::temp_dir().join(path);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        std::fs::remove_file(&path)?;
        file.set_len(POOL_SIZE as u64)?;
        file.write_all(&pixels)?;
        file.flush()?;
        let pool = shm.create_pool(file.as_fd(), POOL_SIZE, &qh, ());
        let buffer =
            pool.create_buffer(0, WIDTH, HEIGHT, STRIDE, wl_shm::Format::Xrgb8888, &qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        event_queue.roundtrip(&mut state)?;
        buffer.destroy();
        pool.destroy();
        std::thread::sleep(std::time::Duration::from_millis(delay));
    }
    top.destroy();
    xdg.destroy();
    surface.destroy();
    event_queue.roundtrip(&mut state)?;
    Ok(())
}

fn put_pixel(pixels: &mut [u8], x: i32, y: i32, color: (u8, u8, u8)) {
    if x < 0 || y < 0 || x >= WIDTH || y >= HEIGHT {
        return;
    }
    let index = (y * STRIDE + x * 4) as usize;
    pixels[index] = color.2;
    pixels[index + 1] = color.1;
    pixels[index + 2] = color.0;
    pixels[index + 3] = 0xFF;
}

pub fn draw_frame(frame: u32) -> Vec<u8> {
    let mut pixels = vec![0u8; POOL_SIZE as usize];
    let background = (8 + (frame % 3) as u8 * 12, 16, 40);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            put_pixel(&mut pixels, x, y, background);
        }
    }
    for x in 0..WIDTH {
        put_pixel(&mut pixels, x, 0, (90, 90, 160));
        put_pixel(&mut pixels, x, HEIGHT - 1, (90, 90, 160));
    }
    for y in 0..HEIGHT {
        put_pixel(&mut pixels, 0, y, (90, 90, 160));
        put_pixel(&mut pixels, WIDTH - 1, y, (90, 90, 160));
    }
    let square_size = 64;
    let square_x = 20 + (frame % 3) as i32 * 110;
    let square_y = 68;
    for y in square_y..square_y + square_size {
        for x in square_x..square_x + square_size {
            put_pixel(&mut pixels, x, y, (255, 200, 40));
        }
    }
    pixels
}
