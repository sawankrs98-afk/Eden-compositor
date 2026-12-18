use winit::event::MouseButton;

#[derive(Default)]
pub struct Pointer {
    pub x: f64,
    pub y: f64,
    pub pressed: Vec<u32>,
}

impl Pointer {
    pub fn motion(&mut self, x: f64, y: f64) {
        self.x = x;
        self.y = y;
    }

    pub fn pixel_position(&self) -> (i32, i32) {
        (self.x.round() as i32, self.y.round() as i32)
    }

    pub fn code(button: MouseButton) -> Option<u32> {
        match button {
            MouseButton::Left => Some(0x110),
            MouseButton::Right => Some(0x111),
            MouseButton::Middle => Some(0x112),
            _ => None,
        }
    }
}
