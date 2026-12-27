use crate::MAX_FRAME_BYTES;

/// Resizes a validated, tightly packed framebuffer while retaining its overlap.
pub(crate) fn resize_bgra(pixels: &mut Vec<u8>, old: (usize, usize), new: (usize, usize)) {
    let (old_stride, new_stride) = (old.0 * 4, new.0 * 4);
    let rows = old.1.min(new.1);
    let len = new_stride * new.1;
    let old_len = pixels.len();
    if len > old_len {
        if len > pixels.capacity() {
            // Nearby negotiated sizes can reuse one allocation during a window
            // drag. Bound the extra capacity even on a Retina or 4K desktop.
            let spare = (len / 16).min(256 * 1024).min(MAX_FRAME_BYTES - len);
            pixels.reserve_exact(len + spare - old_len);
        }
        pixels.resize(len, 0);
    }
    if new_stride > old_stride {
        for row in (0..rows).rev() {
            let from = row * old_stride;
            let to = row * new_stride;
            pixels.copy_within(from..from + old_stride, to);
            pixels[to + old_stride..to + new_stride].fill(0);
        }
    } else if new_stride < old_stride {
        for row in 1..rows {
            let from = row * old_stride;
            pixels.copy_within(from..from + new_stride, row * new_stride);
        }
    }
    let trailing = rows * new_stride;
    let initialized = old_len.min(len);
    if trailing < initialized {
        pixels[trailing..initialized].fill(0);
    }
    pixels.truncate(len);
    if len <= pixels.capacity() / 2 {
        pixels.shrink_to_fit();
    }
}
