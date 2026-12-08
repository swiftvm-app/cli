//! Pictures of the guest's screen as PNG files: 8-bit RGB, compressed with zlib.

/// Each row is filtered the way that leaves the smallest sum of differences, as PNG encoders
/// commonly guess. A desktop is mostly flat colour, which this makes runs of zeros.
fn filtered(width: usize, height: usize, rgb: &[u8]) -> Vec<u8> {
    let stride = width * 3;
    let mut out = Vec::with_capacity((stride + 1) * height);
    let mut candidates = [vec![0u8; stride], vec![0u8; stride], vec![0u8; stride]];
    for y in 0..height {
        let row = &rgb[y * stride..(y + 1) * stride];
        let above = (y > 0).then(|| &rgb[(y - 1) * stride..y * stride]);
        // 0: none, 1: sub (the pixel to the left), 2: up (the pixel above).
        candidates[0].copy_from_slice(row);
        for x in 0..stride {
            let left = if x >= 3 { row[x - 3] } else { 0 };
            candidates[1][x] = row[x].wrapping_sub(left);
            candidates[2][x] = row[x].wrapping_sub(above.map_or(0, |above| above[x]));
        }
        let cost = |bytes: &[u8]| {
            bytes
                .iter()
                .map(|&byte| (byte as i8).unsigned_abs() as u64)
                .sum::<u64>()
        };
        let best = (0..3).min_by_key(|&kind| cost(&candidates[kind])).unwrap_or(0);
        out.push(best as u8);
        out.extend_from_slice(&candidates[best]);
    }
    out
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(kind);
    hasher.update(data);
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&hasher.finalize().to_be_bytes());
}

/// A PNG of `width` by `height` pixels, given as red, green and blue bytes from the top left.
pub(crate) fn encode(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
    assert_eq!(rgb.len(), width as usize * height as usize * 3);
    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    // 8 bits a channel, colour without alpha, the only compression, filtering and order there are.
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    let data = miniz_oxide::deflate::compress_to_vec_zlib(&filtered(width as usize, height as usize, rgb), 6);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut out, b"IHDR", &header);
    chunk(&mut out, b"IDAT", &data);
    chunk(&mut out, b"IEND", &[]);
    out
}

/// The red, green and blue bytes of a PNG that [`encode`] made, with its width and height. `None`
/// for any other kind of picture.
pub(crate) fn decode(png: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if png.get(..8)? != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let (mut at, mut width, mut height, mut data) = (8usize, 0u32, 0u32, Vec::new());
    while at + 12 <= png.len() {
        let length = u32::from_be_bytes(png[at..at + 4].try_into().ok()?) as usize;
        let kind = png.get(at + 4..at + 8)?;
        let body = png.get(at + 8..at + 8 + length)?;
        match kind {
            b"IHDR" => {
                width = u32::from_be_bytes(body.get(..4)?.try_into().ok()?);
                height = u32::from_be_bytes(body.get(4..8)?.try_into().ok()?);
                if body.get(8..)? != [8, 2, 0, 0, 0] {
                    return None;
                }
            }
            b"IDAT" => data.extend_from_slice(body),
            _ => {}
        }
        at += 12 + length;
    }
    let raw = miniz_oxide::inflate::decompress_to_vec_zlib(&data).ok()?;
    let stride = width as usize * 3;
    if raw.len() != (stride + 1) * height as usize {
        return None;
    }
    let mut rgb: Vec<u8> = Vec::with_capacity(stride * height as usize);
    for y in 0..height as usize {
        let line = &raw[y * (stride + 1)..(y + 1) * (stride + 1)];
        for x in 0..stride {
            let left = if x >= 3 { rgb[y * stride + x - 3] } else { 0 };
            let above = if y > 0 { rgb[(y - 1) * stride + x] } else { 0 };
            rgb.push(match line[0] {
                0 => line[1 + x],
                1 => line[1 + x].wrapping_add(left),
                2 => line[1 + x].wrapping_add(above),
                _ => return None,
            });
        }
    }
    Some((width, height, rgb))
}

/// A picture made `scale` times smaller on each side, each pixel the mean of those it covers.
pub(crate) fn shrunk(width: u32, height: u32, rgb: &[u8], scale: f64) -> (u32, u32, Vec<u8>) {
    let (new_width, new_height) = (
        ((f64::from(width) / scale).round() as u32).max(1),
        ((f64::from(height) / scale).round() as u32).max(1),
    );
    let mut out = Vec::with_capacity(new_width as usize * new_height as usize * 3);
    for y in 0..new_height {
        let (top, bottom) = box_of(y, new_height, height);
        for x in 0..new_width {
            let (left, right) = box_of(x, new_width, width);
            let mut sums = [0u64; 3];
            for row in top..bottom {
                for column in left..right {
                    let at = (row as usize * width as usize + column as usize) * 3;
                    for (sum, byte) in sums.iter_mut().zip(&rgb[at..at + 3]) {
                        *sum += u64::from(*byte);
                    }
                }
            }
            let count = u64::from((bottom - top) * (right - left)).max(1);
            out.extend(sums.iter().map(|sum| (sum / count) as u8));
        }
    }
    (new_width, new_height, out)
}

/// The pixels, from `start` to `end`, of the old picture that one pixel `index` of `new` covers.
fn box_of(index: u32, new: u32, old: u32) -> (u32, u32) {
    let start = (u64::from(index) * u64::from(old) / u64::from(new)) as u32;
    let end = ((u64::from(index) + 1) * u64::from(old) / u64::from(new)) as u32;
    (start.min(old - 1), end.clamp(start + 1, old))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_reads_back_as_it_was() {
        let (width, height) = (37, 11);
        let rgb: Vec<u8> = (0..width * height * 3)
            .map(|index| (index * 7 % 251) as u8)
            .collect();
        assert_eq!(decode(&encode(width, height, &rgb)), Some((width, height, rgb)));
        let flat = vec![200; (width * height * 3) as usize];
        assert_eq!(decode(&encode(width, height, &flat)), Some((width, height, flat)));
    }

    #[test]
    fn a_picture_shrinks_by_its_scale() {
        // Two by two pixels of 0, 100, 200 and 40 become one of their mean.
        let rgb: Vec<u8> = [0u8, 100, 200, 40].iter().flat_map(|value| [*value; 3]).collect();
        let (width, height, small) = shrunk(2, 2, &rgb, 2.0);
        assert_eq!((width, height), (1, 1));
        assert_eq!(small, vec![85, 85, 85]);
        assert_eq!(shrunk(2, 2, &rgb, 1.0).2, rgb);
        assert_eq!(decode(b"not a picture"), None);
    }
}
