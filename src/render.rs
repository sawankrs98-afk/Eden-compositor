use crate::compositor::Rect;

fn blend(pixel: u32, background: u32) -> u32 {
    let alpha = pixel >> 24;
    if alpha == 255 {
        return pixel & 0xffffff;
    }
    let mut color = 0;
    for shift in [0, 8, 16] {
        let front = (pixel >> shift) & 255;
        let back = (background >> shift) & 255;
        let value = front + back * (255 - alpha) / 255;
        color |= value.min(255) << shift;
    }
    color
}

pub fn draw(buffer: &mut [u32], width: usize, rects: &[Rect], focused: Option<usize>) {
    buffer.fill(0x172336);
    let height = buffer.len() / width;
    for (i, rect) in rects.iter().enumerate() {
        let left = rect.offset_x as usize;
        let top = rect.offset_y as usize;
        let right = left + rect.frame.width;
        let bottom = top + rect.frame.height;
        for y in top..bottom.min(height) {
            for x in left..right.min(width) {
                let idx = y * width + x;
                let border = x == left || y == top || x + 1 == right || y + 1 == bottom;
                if border && focused == Some(i) {
                    buffer[idx] = 0xffffff;
                } else {
                    let frame = &rect.frame;
                    let pos = (y - top) * frame.width + x - left;
                    buffer[idx] = blend(frame.pixels[pos], buffer[idx]);
                }
            }
        }
    }
}

pub fn draw_cursor(buffer: &mut [u32], width: usize, height: usize, cursor_x: i32, cursor_y: i32) {
    let mut draw_pixel = |x: i32, y: i32, color: u32| {
        if x >= 0 && y >= 0 {
            let x = x as usize;
            let y = y as usize;
            if x < width && y < height {
                buffer[y * width + x] = color;
            }
        }
    };
    for offset in -8..=8 {
        draw_pixel(cursor_x + offset, cursor_y, 0x00000000);
        draw_pixel(cursor_x, cursor_y + offset, 0x00000000);
    }
    for offset in -7..=7 {
        if offset != 0 {
            draw_pixel(cursor_x + offset, cursor_y, 0x00FFFFFF);
            draw_pixel(cursor_x, cursor_y + offset, 0x00FFFFFF);
        }
    }
    draw_pixel(cursor_x, cursor_y, 0x00000000);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_window() {
        let frame = crate::compositor::Frame {
            width: 80,
            height: 60,
            pixels: vec![0xff123456; 80 * 60],
        };
        let mut rect = Rect::new(0, None, frame);
        rect.keep_inside(40, 30);
        let mut buffer = vec![0; 40 * 30];
        let color = 0x123456;
        draw(&mut buffer, 40, &[rect], None);
        assert!(buffer.iter().all(|p| *p == color));
    }

    #[test]
    fn transparent_pixels() {
        assert_eq!(blend(0, 0x112233), 0x112233);
        assert_eq!(blend(0x80800000, 0x0000ff), 0x80007f);
    }
}
