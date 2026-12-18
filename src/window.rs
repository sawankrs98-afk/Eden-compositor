use crate::compositor::{Change, Rect};
use crate::keyboard::Keyboard;
use crate::pointer::Pointer;
use crate::{render, server::Server};
use softbuffer::{Context, Surface};
use std::num::NonZeroU32;
use winit::platform::scancode::PhysicalKeyExtScancode;

use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::{
    application::ApplicationHandler,
    event::{ElementState, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow},
    keyboard::{KeyCode, PhysicalKey},
    window::{Window, WindowId},
};

#[derive(Default)]
struct App {
    server: Option<Server>,
    window: Option<Arc<Window>>,
    context: Option<Context<Arc<Window>>>,
    surface: Option<Surface<Arc<Window>, Arc<Window>>>,
    pointer: Pointer,
    rects: Vec<Rect>,
    focused: Option<usize>,
    dragging: bool,
    drag_offset_x: f64,
    drag_offset_y: f64,
    keyboard: Keyboard,
    terminals: Vec<std::process::Child>,
    inactive: bool,
    first_frame: bool,
    start_foot: bool,
    start_demo: bool,
    closing: Option<Instant>,
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none() {
            let attributes = Window::default_attributes()
                .with_title("Eden")
                .with_inner_size(winit::dpi::LogicalSize::new(900.0, 600.0));
            let window = Arc::new(event_loop.create_window(attributes).unwrap());
            eprintln!("Eden: host window created");
            window.set_cursor_visible(false);
            let context = Context::new(window.clone()).unwrap();
            let surface = Surface::new(&context, window.clone()).unwrap();
            self.window = Some(window.clone());
            self.context = Some(context);
            self.surface = Some(surface);
            window.request_redraw();
        }
    }
    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => {
                if self.closing.is_some() {
                    event_loop.exit();
                    return;
                }
                eprintln!("Eden: host requested close");
                self.closing = Some(Instant::now());
                if let Some(server) = &mut self.server {
                    server.close_all();
                }
            }
            WindowEvent::RedrawRequested => {
                let window = self.window.as_ref().unwrap();
                let surface = self.surface.as_mut().unwrap();
                let size = window.inner_size();
                if size.width == 0 || size.height == 0 {
                    return;
                }
                surface
                    .resize(
                        NonZeroU32::new(size.width).unwrap(),
                        NonZeroU32::new(size.height).unwrap(),
                    )
                    .unwrap();
                let mut buffer = surface.buffer_mut().unwrap();
                let width = size.width as usize;
                for rect in &mut self.rects {
                    rect.keep_inside(size.width, size.height);
                }
                render::draw(&mut buffer, width, &self.rects, self.focused);
                let (cursor_x, cursor_y) = self.pointer.pixel_position();
                render::draw_cursor(&mut buffer, width, size.height as usize, cursor_x, cursor_y);
                window.pre_present_notify();
                buffer.present().unwrap();
                if !self.first_frame {
                    self.first_frame = true;
                    eprintln!("Eden: presented host frame {}x{}", size.width, size.height);
                    if self.closing.is_none() {
                        if self.start_foot {
                            self.open_terminal();
                        }
                        if self.start_demo
                            && let Some(server) = &self.server
                            && let Err(err) = server.start_demo()
                        {
                            eprintln!("Eden: demo failed: {err}");
                        }
                    }
                }
            }
            WindowEvent::Resized(_) => {
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.pointer.motion(position.x, position.y);
                if self.dragging {
                    let x = position.x - self.drag_offset_x;
                    let y = position.y - self.drag_offset_y;
                    if let Some(i) = self.focused {
                        self.rects[i].offset_x = x;
                        self.rects[i].offset_y = y;
                    }
                } else {
                    self.motion();
                }
                self.redraw();
            }
            WindowEvent::CursorLeft { .. } => {
                if let Some(server) = &mut self.server {
                    server.motion(self.pointer.x, self.pointer.y, None);
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if self.dragging {
                    return;
                }
                let Some(server) = &mut self.server else {
                    return;
                };
                match delta {
                    MouseScrollDelta::LineDelta(_, y) if y != 0.0 => {
                        server.scroll(-15.0 * y as f64, Some((-120.0 * y) as i32));
                    }
                    MouseScrollDelta::PixelDelta(pos) if pos.y != 0.0 => {
                        server.scroll(-pos.y, None);
                    }
                    _ => {}
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let Some(code) = Pointer::code(button) else {
                    return;
                };
                let pressed = state == ElementState::Pressed;
                if pressed {
                    self.focus_at_pointer();
                    self.sync_focus();
                    if code == 0x110 && self.keyboard.alt() && self.focused.is_some() {
                        self.dragging = true;
                        return;
                    }
                    self.pointer.pressed.push(code);
                } else if self.dragging && code == 0x110 {
                    self.dragging = false;
                    self.motion();
                    return;
                } else {
                    if !self.pointer.pressed.contains(&code) {
                        return;
                    }
                    self.pointer.pressed.retain(|b| *b != code);
                }
                self.motion();
                if let Some(server) = &mut self.server {
                    server.button(code, pressed);
                }
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                if event.repeat || is_synthetic {
                    return;
                }
                let PhysicalKey::Code(code) = event.physical_key else {
                    return;
                };
                let pressed = event.state == ElementState::Pressed;
                if self.keyboard.shortcut(code, pressed) {
                    if pressed && code == KeyCode::Enter {
                        self.open_terminal();
                    } else if pressed
                        && let (Some(i), Some(server)) = (self.focused, &self.server)
                        && let Some(surface) = &self.rects[i].client
                    {
                        server.close(surface);
                    }
                } else if let Some(scan) = code.to_scancode()
                    && let Some(server) = &mut self.server
                {
                    server.key(scan, pressed);
                }
            }
            WindowEvent::Focused(active) => {
                self.inactive = !active;
                if !active {
                    self.dragging = false;
                    if let Some(server) = &mut self.server {
                        for key in self.keyboard.release_all() {
                            if let Some(scan) = key.to_scancode() {
                                server.key(scan, false);
                            }
                        }
                        for button in self.pointer.pressed.drain(..) {
                            server.button(button, false);
                        }
                    }
                }
                self.sync_focus();
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + Duration::from_millis(16),
        ));
        self.terminals.retain_mut(|child| match child.try_wait() {
            Ok(None) => true,
            Ok(Some(status)) => {
                eprintln!("Eden: foot exited with {status}");
                false
            }
            Err(err) => {
                eprintln!("Eden: unable to check foot: {err}");
                false
            }
        });
        if let Some(start) = self.closing
            && ((self.terminals.is_empty() && self.rects.is_empty())
                || start.elapsed() >= Duration::from_secs(2))
        {
            event_loop.exit();
            return;
        }
        let Some(server) = &mut self.server else {
            return;
        };
        match server.update() {
            Ok(changes) => {
                if changes.is_empty() {
                    return;
                }
                let mut mapped = false;
                for change in changes {
                    let n = self.rects.len();
                    self.apply(change);
                    mapped |= n != self.rects.len();
                }
                if mapped {
                    self.sync_focus();
                    if !self.dragging {
                        self.motion();
                    }
                } else {
                    self.redraw();
                }
            }
            Err(err) => {
                eprintln!("Wayland server stopped: {err}");
                event_loop.exit();
            }
        }
    }
}

impl App {
    fn redraw(&self) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn open_terminal(&mut self) {
        if let Some(server) = &self.server {
            match server.terminal() {
                Ok(child) => self.terminals.push(child),
                Err(err) => eprintln!("Cannot start foot: {err}"),
            }
        }
    }

    fn hit(&self) -> Option<usize> {
        self.rects.iter().rposition(|rect| {
            self.pointer.x >= rect.offset_x
                && self.pointer.x < rect.offset_x + rect.frame.width as f64
                && self.pointer.y >= rect.offset_y
                && self.pointer.y < rect.offset_y + rect.frame.height as f64
        })
    }

    fn motion(&mut self) {
        let target = self.hit().and_then(|i| {
            let rect = &self.rects[i];
            Some((rect.client.clone()?, rect.offset_x, rect.offset_y))
        });
        if let Some(server) = &mut self.server {
            server.motion(self.pointer.x, self.pointer.y, target);
        }
    }

    fn sync_focus(&mut self) {
        let mut surface = None;
        if !self.inactive
            && let Some(i) = self.focused
        {
            surface = self.rects[i].client.clone();
        }
        if let Some(server) = &mut self.server {
            server.focus(surface);
        }
        self.redraw();
    }

    fn focus_at_pointer(&mut self) {
        let Some(i) = self.hit() else {
            self.focused = None;
            self.dragging = false;
            return;
        };
        let rect = self.rects.remove(i);
        self.drag_offset_x = self.pointer.x - rect.offset_x;
        self.drag_offset_y = self.pointer.y - rect.offset_y;
        self.focused = Some(self.rects.len());
        self.rects.push(rect);
    }

    fn apply(&mut self, change: Change) {
        match change {
            Change::Show(surface, frame) => {
                let idx = self
                    .rects
                    .iter()
                    .position(|r| r.client.as_ref() == Some(&surface));
                if let Some(i) = idx {
                    self.rects[i].frame = frame;
                    return;
                }
                let n = self.rects.len();
                eprintln!("Eden: mapped client frame {}x{}", frame.width, frame.height);
                self.rects.push(Rect::new(n, Some(surface), frame));
                self.focused = Some(n);
                self.dragging = false;
            }
            Change::Remove(surface) => {
                let idx = self
                    .rects
                    .iter()
                    .position(|r| r.client.as_ref() == Some(&surface));
                if let Some(i) = idx {
                    self.rects.remove(i);
                    if self.focused == Some(i) {
                        self.dragging = false;
                    }
                    if self.focused.is_some() {
                        self.focused = self.rects.len().checked_sub(1);
                    }
                }
            }
        }
    }
}

pub fn run(demo: bool, terminal: bool) -> Result<(), Box<dyn std::error::Error>> {
    let event_loop = winit::event_loop::EventLoop::new()?;
    let server = Server::new()?;
    let mut app = App {
        start_foot: terminal,
        start_demo: demo,
        server: Some(server),
        ..App::default()
    };
    event_loop.run_app(&mut app)?;
    eprintln!("Eden: event loop ended");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires unrestricted local Wayland socket I/O"]
    fn client_frames() {
        let mut app = App::default();
        let mut pixels = vec![0; 640 * 400];
        let mut count = 0;
        crate::server::test_client(|change| {
            app.apply(change);
            if app.rects.is_empty() {
                return;
            }
            assert_eq!(app.rects.len(), 1);
            assert_eq!(app.focused, Some(0));
            if count == 0 {
                app.rects[0].offset_x = 80.0;
            }
            render::draw(&mut pixels, 640, &app.rects, app.focused);
            assert_eq!(pixels[160 * 640 + 110 + count * 110], 0xffc828);
            assert_eq!(pixels[60 * 640 + 80], 0xffffff);
            count += 1;
        });
        assert_eq!(count, 3);
        assert!(app.rects.is_empty());
        assert!(app.focused.is_none());
    }

    #[test]
    fn focus_and_raise() {
        let mut app = App::default();
        for i in 0..2 {
            let frame = crate::compositor::Frame {
                width: 200,
                height: 180,
                pixels: vec![0; 200 * 180],
            };
            app.rects.push(Rect::new(i, None, frame));
        }
        let first = app.rects[0].offset_x;
        app.pointer.motion(70.0, 70.0);
        app.focus_at_pointer();
        assert_eq!(app.focused, Some(1));
        assert!(!app.dragging);
        assert_eq!(app.drag_offset_x, 10.0);
        app.pointer.motion(160.0, 160.0);
        app.focus_at_pointer();
        assert_eq!(app.rects[1].offset_x, first);
        app.pointer.motion(0.0, 0.0);
        app.focus_at_pointer();
        assert!(!app.dragging);
        assert!(app.focused.is_none());
    }
}
