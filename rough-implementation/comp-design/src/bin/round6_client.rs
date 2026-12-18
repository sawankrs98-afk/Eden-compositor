// This small Wayland client draws a moving square into shared memory and
// attaches each frame to a surface. The server reads the committed pixels
// and saves them as PPM images.
//
// The data flow is: connect -> bind protocol globals -> create a surface ->
// write pixels -> attach a shared-memory buffer -> commit the surface.
//
// Start the server first, then run this client in another terminal:
//   XDG_RUNTIME_DIR=/tmp/wl6 cargo run --bin round6_surfaces
//   XDG_RUNTIME_DIR=/tmp/wl6 WAYLAND_DISPLAY=wayland-1 cargo run --bin round6_client
//
// The client talks only to the socket named in WAYLAND_DISPLAY. This keeps
// the test separate from the compositor running your desktop.

// We need a file to share pixels through. Nothing is left on disk: the file
// is unlinked right after opening it (see below).
use std::fs::OpenOptions;
// Write pixel bytes into that file.
use std::io::Write;
// AsFd lets us pass `file.as_fd()` (a borrowed file descriptor) to the
// protocol call, which is how the fd is sent to the server over the socket.
use std::os::fd::AsFd;

use wayland_client::{
    // Connection is the socket to the server; QueueHandle hands events to
    // objects; Proxy is the trait every protocol object implements.
    Connection,
    // Dispatch is the trait that says "here is what to do when an event for
    // protocol object X arrives". Every object we create needs one.
    Dispatch,
    Proxy,
    QueueHandle,
    // GlobalList is the server's catalogue of globals (from wl_registry).
    globals::{GlobalListContents, registry_queue_init},
    // The protocol types themselves. These are generated from the official
    // Wayland XML, so the method names match the protocol spec 1:1.
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_registry::WlRegistry,
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};

// The image we draw. 320x200 is small and fast to send.
// These are top-of-file consts (not variables inside main) because the
// drawing helper below needs them too.
const WIDTH: i32 = 320;
const HEIGHT: i32 = 200;
// "Stride" = how many bytes one row takes. 4 bytes per pixel for 32-bit
// formats (blue, green, red, unused).
const STRIDE: i32 = WIDTH * 4;
// The whole pool: all rows, all pixels.
const POOL_SIZE: i32 = STRIDE * HEIGHT;

// This client sends requests and ignores protocol events for now.
struct ClientState;

// The wl_registry is special: it already has a user-data type provided by
// wayland-client (GlobalListContents) because registry_queue_init uses it.
// We implement Dispatch so the compiler is satisfied, and ignore the events.
impl Dispatch<WlRegistry, GlobalListContents> for ClientState {
    fn event(
        _state: &mut ClientState,
        _proxy: &WlRegistry,
        _event: <WlRegistry as Proxy>::Event,
        _data: &GlobalListContents,
        _conn: &Connection,
        _qhandle: &QueueHandle<ClientState>,
    ) {
        // Nothing to do: globals.bind() (below) does all the real work.
    }
}

// All our other protocol objects are created with user data `()`, and they
// all need the same "ignore every event" Dispatch impl. Writing that block
// five times by hand is noise, so a tiny macro repeats it for us. A macro is
// Rust's "fill in this template" tool; `$interface` is the type to plug in.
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
                // This test creates a fresh buffer for each frame, so it does not
                // need to handle wl_buffer.release and reuse old storage.
            }
        }
    };
}

// The five objects we create or bind. Each name in brackets is the protocol
// interface; the macro block above is pasted once per line.
ignore_events!(WlCompositor);
ignore_events!(WlShm);
ignore_events!(WlSurface);
ignore_events!(WlShmPool);
ignore_events!(WlBuffer);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Step 1: find the socket. connect_to_env() reads $WAYLAND_DISPLAY and
    // $XDG_RUNTIME_DIR -- if either is wrong we get a clean error instead of
    // silently talking to the user's real desktop compositor.
    let conn = Connection::connect_to_env()?;

    // Step 2: ask the server for its global list, and create the event queue
    // that will carry events for OUR objects. `registry_queue_init` sends a
    // wl_display.sync and waits, so by the time it returns `globals` is full.
    let (globals, mut event_queue) = registry_queue_init::<ClientState>(&conn)?;
    // The handle is how we say "this new object delivers its events to this
    // queue" while creating it.
    let qh = event_queue.handle();

    // Step 3: bind the two interfaces we need.
    // `bind` picks a version the server advertised (we accept 1..=5 for the
    // compositor, 1..=1 for shm -- shm never went past version 1).
    // If the server did not advertise the global, bind returns Err.
    let compositor: WlCompositor = globals.bind(&qh, 1..=5, ())?;
    let shm: WlShm = globals.bind(&qh, 1..=1, ())?;

    // Step 4: the surface. This is the rectangle the compositor manages; on
    // its own it has no size and no pixels. It only becomes visible when a
    // buffer is attached AND committed. A later shell protocol will give it a window role.
    let surface = compositor.create_surface(&qh, ());

    // A little mutable state value for the event queue to write into.
    let mut state = ClientState;

    println!("connected; sending 3 frames of {WIDTH}x{HEIGHT}");

    for frame in 0..3u32 {
        // Step 5a: paint the frame, byte by byte, into a Vec<u8>.
        let pixels = draw_frame(frame);

        // Step 5b: create the shared-memory file that will hold those bytes.
        // A real client usually calls memfd_create(); a regular file in /tmp
        // works exactly the same for wl_shm and is easier to understand.
        let path = format!("/tmp/round6-client-{}-{frame}.shm", std::process::id());
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)?;
        // Unlink immediately: the open fd keeps the memory alive, but the
        // name disappears, so nothing is left behind on disk. (This is the
        // same trick memfd_create does for you.)
        std::fs::remove_file(&path)?;

        // The pool must be exactly as long as the protocol will claim.
        file.set_len(POOL_SIZE as u64)?;
        file.write_all(&pixels)?;
        file.flush()?;

        // Step 5c: tell the server about the memory: a wl_shm_pool is "these
        // bytes, starting at this fd". Then cut a buffer out of the pool.
        // offset 0 = start of the file, stride = bytes per row.
        let pool = shm.create_pool(file.as_fd(), POOL_SIZE, &qh, ());
        let buffer = pool.create_buffer(
            0,
            WIDTH,
            HEIGHT,
            STRIDE,
            wl_shm::Format::Xrgb8888, // X = unused alpha byte, RGB is opaque
            &qh,
            (),
        );

        // Step 5d: attach + commit. Two separate requests on purpose:
        // attach changes the *pending* state, commit applies it. The server
        // is not allowed to look at the surface until the commit arrives --
        // that atomic swap is the whole point of the Wayland design.
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();

        // Step 5e: wait until the server has actually handled everything we
        // sent (roundtrip = send wl_display.sync, then process events until
        // the matching done event comes back). Without this the loop could
        // race ahead and overflow the socket buffer.
        event_queue.roundtrip(&mut state)?;

        println!("frame {frame} committed");
        // Small pause so the frames are visibly different in time, not just
        // in content.
        std::thread::sleep(std::time::Duration::from_millis(200));
    }

    // Dropping the objects at the end of main sends their destroy requests.
    // Dropping `conn` closes the socket; the server sees the hangup.
    println!("done");
    Ok(())
}

// ---------------------------------------------------------------------------
// Drawing. Pure pixel pushing, no Wayland involved.
// ---------------------------------------------------------------------------

// Put one pixel into the byte vector.
// color is (red, green, blue); the file needs blue, green, red, unused --
// hence the reversed order when writing.
fn put_pixel(pixels: &mut [u8], x: i32, y: i32, color: (u8, u8, u8)) {
    // Silently drop out-of-bounds pixels; drawing code on real apps does the
    // same thing at the edges of a window.
    if x < 0 || y < 0 || x >= WIDTH || y >= HEIGHT {
        return;
    }
    let index = (y * STRIDE + x * 4) as usize;
    pixels[index] = color.2; // blue
    pixels[index + 1] = color.1; // green
    pixels[index + 2] = color.0; // red
    pixels[index + 3] = 0xFF; // unused by Xrgb8888, set anyway
}

// Paint one frame: background, a border, and a square that walks right.
fn draw_frame(frame: u32) -> Vec<u8> {
    let mut pixels = vec![0u8; POOL_SIZE as usize];

    // Background gets a little lighter every frame, so the three files are
    // obviously different even if you only glance at them.
    let background = (8 + frame as u8 * 12, 16, 40);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            put_pixel(&mut pixels, x, y, background);
        }
    }

    // A one-pixel frame around the edge: proves orientation and full size.
    for x in 0..WIDTH {
        put_pixel(&mut pixels, x, 0, (90, 90, 160));
        put_pixel(&mut pixels, x, HEIGHT - 1, (90, 90, 160));
    }
    for y in 0..HEIGHT {
        put_pixel(&mut pixels, 0, y, (90, 90, 160));
        put_pixel(&mut pixels, WIDTH - 1, y, (90, 90, 160));
    }

    // The moving square: 64x64, starting at x=20 and stepping 110 pixels per
    // frame (20, 130, 240 -- the last one still fits: 240 + 64 = 304 < 320).
    let square_size = 64;
    let square_x = 20 + frame as i32 * 110;
    let square_y = 68;
    for y in square_y..square_y + square_size {
        for x in square_x..square_x + square_size {
            put_pixel(&mut pixels, x, y, (255, 200, 40)); // yellow
        }
    }

    pixels
}
