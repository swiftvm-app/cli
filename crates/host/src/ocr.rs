//! What is written on a picture of the screen, for where the guest's accessibility says nothing:
//! a login screen, a game, an application that draws its own controls.
//!
//! A Mac reads it with Vision, which ships with it. Elsewhere `tesseract` does, if it is
//! installed. Without either there is no answer, which is not the same as nothing written.

use crate::Picture;
use crate::elements::{OcrLine, Rect};

/// The lines of text in `picture`, with their places in points. `None` if this computer can't
/// read pictures.
pub fn lines(picture: &Picture) -> Option<Vec<OcrLine>> {
    #[cfg(target_os = "macos")]
    {
        vision::lines(picture)
    }
    #[cfg(not(target_os = "macos"))]
    {
        tesseract_lines(picture)
    }
}

fn point(pixels: f64, scale: f64) -> i64 {
    (pixels / scale).round() as i64
}

/// A line of `width` by `height` pixels at (`x`, `y`) in the picture, as a rectangle in points.
fn line(text: String, x: f64, y: f64, width: f64, height: f64, scale: f64) -> Option<OcrLine> {
    let text = text.trim().to_string();
    (!text.is_empty()).then(|| OcrLine {
        text,
        frame: Rect::new(
            point(x, scale),
            point(y, scale),
            point(width, scale).max(1),
            point(height, scale).max(1),
        ),
    })
}

#[cfg(not(target_os = "macos"))]
fn tesseract_lines(picture: &Picture) -> Option<Vec<OcrLine>> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut child = Command::new("tesseract")
        .args(["stdin", "stdout", "tsv"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut input = child.stdin.take()?;
    let png = picture.png.clone();
    std::thread::spawn(move || _ = input.write_all(&png));
    let output = child.wait_with_output().ok()?;
    output
        .status
        .success()
        .then(|| parse_tsv(&String::from_utf8_lossy(&output.stdout), picture.scale))
}

/// Tesseract's tab-separated words, put together into the lines they are on.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn parse_tsv(tsv: &str, scale: f64) -> Vec<OcrLine> {
    use std::collections::BTreeMap;
    // The left, top, right and bottom of what holds the words of a line.
    type Area = (f64, f64, f64, f64);
    // (block, paragraph, line) -> words and the box that holds them.
    let mut lines: BTreeMap<(u32, u32, u32), (Vec<String>, Area)> = BTreeMap::new();
    for row in tsv.lines().skip(1) {
        let fields: Vec<&str> = row.split('\t').collect();
        if fields.len() < 12 || fields[0] != "5" || fields[10].parse::<f64>().unwrap_or(0.0) < 30.0 {
            continue;
        }
        let number = |index: usize| fields[index].parse::<f64>().unwrap_or(0.0);
        let text = fields[11].trim();
        if text.is_empty() {
            continue;
        }
        let key = (number(2) as u32, number(3) as u32, number(4) as u32);
        let (left, top, width, height) = (number(6), number(7), number(8), number(9));
        let entry = lines
            .entry(key)
            .or_insert_with(|| (Vec::new(), (left, top, left + width, top + height)));
        entry.0.push(text.to_string());
        let area = &mut entry.1;
        area.0 = area.0.min(left);
        area.1 = area.1.min(top);
        area.2 = area.2.max(left + width);
        area.3 = area.3.max(top + height);
    }
    lines
        .into_values()
        .filter_map(|(words, (left, top, right, bottom))| {
            line(words.join(" "), left, top, right - left, bottom - top, scale)
        })
        .collect()
}

#[cfg(target_os = "macos")]
mod vision {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::{NSArray, NSData, NSDictionary, NSError, NSRect, NSString};

    use super::{OcrLine, Picture, line};

    #[link(name = "Vision", kind = "framework")]
    unsafe extern "C" {}

    pub fn lines(picture: &Picture) -> Option<Vec<OcrLine>> {
        // Safety: the classes and selectors are Vision's, called as its documentation says: a
        // request that takes a picture's bytes, and observations that tell lines and their boxes.
        unsafe {
            let data = NSData::with_bytes(&picture.png);
            let options = NSDictionary::<NSString, AnyObject>::new();
            let handler: Retained<AnyObject> = msg_send![
                msg_send![class!(VNImageRequestHandler), alloc],
                initWithData: &*data,
                options: &*options
            ];
            let request: Retained<AnyObject> = msg_send![class!(VNRecognizeTextRequest), new];
            // Accurate, and no guessing at words: what is on a screen is names and codes.
            let _: () = msg_send![&*request, setRecognitionLevel: 0isize];
            let _: () = msg_send![&*request, setUsesLanguageCorrection: false];
            let requests = NSArray::from_slice(&[&*request]);
            let done: Result<(), Retained<NSError>> =
                msg_send![&*handler, performRequests: &*requests, error: _];
            done.ok()?;
            let results: Option<Retained<NSArray<AnyObject>>> = msg_send![&*request, results];
            let (width, height) = (f64::from(picture.width), f64::from(picture.height));
            let mut found = Vec::new();
            for observation in results?.iter() {
                let candidates: Retained<NSArray<AnyObject>> =
                    msg_send![&*observation, topCandidates: 1usize];
                let Some(best) = candidates.firstObject() else {
                    continue;
                };
                let text: Retained<NSString> = msg_send![&*best, string];
                // Normalized to the picture, from its bottom left.
                let area: NSRect = msg_send![&*observation, boundingBox];
                found.extend(line(
                    text.to_string(),
                    area.origin.x * width,
                    (1.0 - area.origin.y - area.size.height) * height,
                    area.size.width * width,
                    area.size.height * height,
                    picture.scale,
                ));
            }
            Some(found)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tesseracts_words_make_lines_in_points() {
        let tsv = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
5\t1\t1\t1\t1\t1\t100\t200\t60\t20\t91\tSave\n\
5\t1\t1\t1\t1\t2\t170\t200\t80\t20\t90\tchanges\n\
5\t1\t1\t1\t2\t1\t100\t240\t40\t20\t12\tnoise\n\
5\t1\t2\t1\t1\t1\t10\t10\t30\t10\t95\tTop\n";
        let lines = parse_tsv(tsv, 2.0);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "Save changes");
        assert_eq!(lines[0].frame, Rect::new(50, 100, 75, 10));
        assert_eq!(lines[1].text, "Top");
    }
}
