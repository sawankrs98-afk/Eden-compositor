use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;

pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u32>,
}

pub enum Change {
    Show(WlSurface, Frame),
    Remove(WlSurface),
}

pub struct Rect {
    pub offset_x: f64,
    pub offset_y: f64,
    pub client: Option<WlSurface>,
    pub frame: Frame,
}

impl Rect {
    pub fn new(n: usize, client: Option<WlSurface>, frame: Frame) -> Self {
        Self {
            offset_x: 60.0 + 55.0 * (n % 7) as f64,
            offset_y: 60.0 + 40.0 * (n % 7) as f64,
            client,
            frame,
        }
    }

    pub fn keep_inside(&mut self, width: u32, height: u32) {
        let max_x = (width as f64 - self.frame.width as f64).max(0.0);
        let max_y = (height as f64 - self.frame.height as f64).max(0.0);
        self.offset_x = self.offset_x.clamp(0.0, max_x);
        self.offset_y = self.offset_y.clamp(0.0, max_y);
    }
}
