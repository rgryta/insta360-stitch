//! The metadata of a stitched photo: other programs then show it as a sphere, with its date and its place.

use std::io::{BufReader, Read};

use crate::error::{invalid, Result};

const XMP_HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const EXIF_HEADER: &[u8] = b"Exif\0\0";
const SOI: [u8; 2] = [0xff, 0xd8];
const APP0: u8 = 0xe0;
const APP1: u8 = 0xe1;
const SOS: u8 = 0xda;

/// The body of the JPEG segment APP1 with the XMP packet of a 360 degree photo of `width` x `height` pixels.
pub fn panorama_xmp(width: usize, height: usize) -> Vec<u8> {
    let xmp = format!(
        concat!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">"#,
            r#"<rdf:Description rdf:about="" xmlns:GPano="http://ns.google.com/photos/1.0/panorama/" "#,
            r#"GPano:ProjectionType="equirectangular" GPano:UsePanoramaViewer="True" "#,
            r#"GPano:FullPanoWidthPixels="{w}" GPano:FullPanoHeightPixels="{h}" "#,
            r#"GPano:CroppedAreaImageWidthPixels="{w}" GPano:CroppedAreaImageHeightPixels="{h}" "#,
            r#"GPano:CroppedAreaLeftPixels="0" GPano:CroppedAreaTopPixels="0" "#,
            // The initial view of the Insta360 Studio export.
            r#"GPano:InitialViewVerticalFOVDegrees="95" GPano:InitialHorizontalFOVDegrees="100" "#,
            r#"GPano:StitchingSoftware="insta360-stitch"/></rdf:RDF></x:xmpmeta>"#
        ),
        w = width,
        h = height
    );
    [XMP_HEADER, xmp.as_bytes()].concat()
}

/// The EXIF segment of a JPEG file (the APP1 segment that starts with "Exif\0\0"), without its marker and
/// length. `None` if the file has no EXIF segment before the image data.
pub fn exif_segment(jpeg: impl Read) -> Option<Vec<u8>> {
    let mut jpeg = BufReader::new(jpeg);
    let mut two = [0u8; 2];
    jpeg.read_exact(&mut two).ok()?;
    if two != SOI {
        return None;
    }
    loop {
        let mut marker = [0u8; 2];
        jpeg.read_exact(&mut marker).ok()?;
        // SOS (start of the image data) or not a marker: no more segments.
        if marker[0] != 0xff || marker[1] == SOS {
            return None;
        }
        jpeg.read_exact(&mut two).ok()?;
        let len = usize::from(u16::from_be_bytes(two)).checked_sub(2)?;
        let mut data = vec![0u8; len];
        jpeg.read_exact(&mut data).ok()?;
        if marker[1] == APP1 && data.starts_with(EXIF_HEADER) {
            return Some(data);
        }
    }
}

/// Adds the metadata to the JPEG file `jpeg` of a stitched photo, without a new encode: the packet that makes other
/// programs show it in 360 degrees, and the EXIF data (the time and the GPS position) of `source`, the photo of the
/// camera. It replaces an XMP packet and EXIF data that the file has. The photo must be two times as wide as high.
pub fn add_photo_metadata(jpeg: &[u8], mut source: impl Read) -> Result<Vec<u8>> {
    let (mut app0, mut own_exif, mut others) = (Vec::new(), None, Vec::new());
    let mut size = None;
    let mut at = SOI.len();
    if !jpeg.starts_with(&SOI) {
        return invalid("the photo is not a JPEG file");
    }
    loop {
        let Some(&[0xff, marker, high, low]) = jpeg.get(at..at + 4) else {
            return invalid("the JPEG file is damaged");
        };
        if marker == SOS {
            break;
        }
        let end = at + 2 + usize::from(u16::from_be_bytes([high, low]));
        let Some(data) = jpeg.get(at + 4..end) else {
            return invalid("the JPEG file is damaged");
        };
        let segment = &jpeg[at..end];
        match marker {
            APP0 if at == SOI.len() => app0 = segment.to_vec(),
            APP1 if data.starts_with(XMP_HEADER) => {}
            APP1 if data.starts_with(EXIF_HEADER) => own_exif = Some(data.to_vec()),
            _ => others.extend_from_slice(segment),
        }
        // The start of a frame: the precision (1 byte), then the height and the width. 0xc4, 0xc8 and 0xcc are not one.
        if matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
            if let Some(&[_, h0, h1, w0, w1]) = data.get(..5) {
                let value = |high, low| usize::from(u16::from_be_bytes([high, low]));
                size = Some((value(w0, w1), value(h0, h1)));
            }
        }
        at = end;
    }
    let Some((width, height)) = size.filter(|&(width, height)| height > 0 && width == 2 * height)
    else {
        return invalid("the photo is not a panorama: it must be two times as wide as high");
    };
    let mut head = [0; 2];
    source.read_exact(&mut head)?;
    if head != SOI {
        return invalid("the source is not a photo of the camera");
    }
    let exif = exif_segment(SOI.chain(source)).or(own_exif);
    let mut out = [&SOI[..], &app0].concat();
    for data in exif.into_iter().chain([panorama_xmp(width, height)]) {
        out.extend([0xff, APP1]);
        out.extend((data.len() as u16 + 2).to_be_bytes());
        out.extend(data);
    }
    out.extend(others);
    out.extend_from_slice(&jpeg[at..]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const JFIF: &[u8] = b"JFIF\0\x01\x01";
    const EXIF: &[u8] = b"Exif\0\0MM\0*";
    const ICC: &[u8] = b"ICC_PROFILE\0\x01\x01";
    const DATA: &[u8] = &[
        0xff, 0xda, 0, 2, 0x12, 0xff, 0, 0xff, 0xe1, 0, 8, 0xff, 0xd9,
    ];

    fn segment(marker: u8, data: &[u8]) -> Vec<u8> {
        let len = (data.len() as u16 + 2).to_be_bytes();
        [&[0xff, marker], &len[..], data].concat()
    }

    fn frame(width: u16, height: u16) -> Vec<u8> {
        let size = [height.to_be_bytes(), width.to_be_bytes()].concat();
        segment(0xc0, &[&[8], &size[..], &[1, 1, 0x11, 0]].concat())
    }

    fn file(segments: &[Vec<u8>]) -> Vec<u8> {
        [&SOI[..], &segments.concat(), DATA].concat()
    }

    #[test]
    fn a_photo_gets_the_packet_and_the_exif_data_of_its_source() {
        let source = file(&[segment(0xe1, EXIF), frame(16, 8)]);
        let xmp = segment(0xe1, &panorama_xmp(64, 32));
        let photo = file(&[segment(0xe0, JFIF), segment(0xe2, ICC), frame(64, 32)]);
        let want = file(&[
            segment(0xe0, JFIF),
            segment(0xe1, EXIF),
            xmp.clone(),
            segment(0xe2, ICC),
            frame(64, 32),
        ]);
        let done = add_photo_metadata(&photo, &source[..]).unwrap();
        assert!(done == want);
        // The packet and the EXIF data of the file go away: a second call changes nothing.
        assert!(add_photo_metadata(&done, &source[..]).unwrap() == want);
        // A photo without EXIF data gives only the packet, and the photo keeps its own data.
        let plain = file(&[frame(16, 8)]);
        let own = file(&[segment(0xe1, EXIF), frame(64, 32)]);
        assert!(
            add_photo_metadata(&own, &plain[..]).unwrap()
                == file(&[segment(0xe1, EXIF), xmp, frame(64, 32)])
        );
    }

    #[test]
    fn a_file_that_is_not_the_jpeg_file_of_a_panorama_is_an_error() {
        let source = file(&[segment(0xe1, EXIF)]);
        let good = file(&[segment(0xe0, JFIF), frame(64, 32)]);
        for (what, bad) in [
            ("a PNG file", b"\x89PNG\r\n\x1a\n".to_vec()),
            ("no data", Vec::new()),
            ("a cut file", good[..good.len() - DATA.len() - 4].to_vec()),
            ("no size", file(&[segment(0xe0, JFIF)])),
            ("the photo of the camera", file(&[frame(32, 32)])),
        ] {
            let error = add_photo_metadata(&bad, &source[..]);
            assert!(
                matches!(error, Err(crate::Error::InvalidArgument(_))),
                "{what}"
            );
        }
        assert!(add_photo_metadata(&good, &b"GIF89a"[..]).is_err());
    }
}
