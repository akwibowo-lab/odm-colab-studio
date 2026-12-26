use std::fs;
use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};

use exif::{In, Tag, Value};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{ImageFormat, ImageReader};
use img_parts::jpeg::{Jpeg, JpegSegment, markers};
use rayon::prelude::*;
use serde::Serialize;

use crate::Result;

#[derive(Debug, Serialize)]
pub struct Scan {
    pub photos: usize,
    pub without_gps: Vec<String>,
    pub ignored_files: usize,
    pub total_bytes: u64,
    /// Zona UTM dari rata-rata lokasi foto, untuk ditampilkan saja.
    pub utm_epsg: Option<u32>,
}

pub fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// Foto JPG langsung di dalam `dir` (terurut), dan jumlah file lain yang diabaikan.
pub fn list(dir: &Path) -> Result<(Vec<PathBuf>, usize)> {
    let read_error = |e| format!("Folder foto tidak bisa dibaca ({}): {e}", dir.display());
    let mut photos = Vec::new();
    let mut ignored = 0;
    for entry in fs::read_dir(dir).map_err(read_error)? {
        let path = entry.map_err(read_error)?.path();
        if !path.is_file() {
            continue;
        }
        let ext = path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
        if ext == "jpg" || ext == "jpeg" { photos.push(path) } else { ignored += 1 }
    }
    photos.sort();
    Ok((photos, ignored))
}

pub fn scan(dir: &Path) -> Result<Scan> {
    let (photos, ignored_files) = list(dir)?;
    let locations: Vec<_> = photos.par_iter().map(|p| gps(p)).collect();
    let found: Vec<_> = locations.iter().flatten().collect();
    let mean = |values: &dyn Fn(&(f64, f64)) -> f64| found.iter().map(|l| values(l)).sum::<f64>() / found.len() as f64;
    Ok(Scan {
        utm_epsg: (!found.is_empty()).then(|| utm_epsg(mean(&|l| l.0), mean(&|l| l.1))),
        without_gps: photos.iter().zip(&locations).filter(|(_, l)| l.is_none()).map(|(p, _)| file_name(p)).collect(),
        total_bytes: photos.iter().filter_map(|p| p.metadata().ok()).map(|m| m.len()).sum(),
        photos: photos.len(),
        ignored_files,
    })
}

/// Lintang dan bujur dari EXIF. Foto tanpa GPS, rusak, atau berkoordinat 0,0 menghasilkan `None`.
fn gps(path: &Path) -> Option<(f64, f64)> {
    let mut reader = BufReader::new(fs::File::open(path).ok()?);
    let exif = exif::Reader::new().read_from_container(&mut reader).ok()?;
    let degrees = |tag, ref_tag, negative: u8| {
        let Value::Rational(dms) = &exif.get_field(tag, In::PRIMARY)?.value else { return None };
        let value = dms.first()?.to_f64()
            + dms.get(1).map_or(0.0, |m| m.to_f64() / 60.0)
            + dms.get(2).map_or(0.0, |s| s.to_f64() / 3600.0);
        let is_negative = match &exif.get_field(ref_tag, In::PRIMARY)?.value {
            Value::Ascii(v) => v.first()?.first() == Some(&negative),
            _ => return None,
        };
        value.is_finite().then_some(if is_negative { -value } else { value })
    };
    let lat = degrees(Tag::GPSLatitude, Tag::GPSLatitudeRef, b'S')?;
    let lon = degrees(Tag::GPSLongitude, Tag::GPSLongitudeRef, b'W')?;
    (lat != 0.0 || lon != 0.0).then_some((lat, lon))
}

fn utm_epsg(lat: f64, lon: f64) -> u32 {
    let zone = (((lon + 180.0) / 6.0).floor() as u32 + 1).clamp(1, 60);
    zone + if lat < 0.0 { 32700 } else { 32600 }
}

pub struct Prepared {
    pub jpeg: Vec<u8>,
    /// Ukuran baru dibagi ukuran asli.
    pub scale: f64,
}

/// Baca foto dan perkecil jika sisi panjangnya melebihi `max_side`. Segmen EXIF, XMP, dan profil
/// warna disalin utuh, karena ODM membaca GPS dan data kamera dari sana.
pub fn prepare(path: &Path, max_side: Option<u32>) -> Result<Prepared> {
    let fail = |e: &dyn std::fmt::Display| format!("Foto {} tidak bisa diproses: {e}", file_name(path));
    let original = fs::read(path).map_err(|e| fail(&e))?;
    let (width, height) = ImageReader::with_format(Cursor::new(&original), ImageFormat::Jpeg)
        .into_dimensions()
        .map_err(|e| fail(&e))?;
    let Some(max_side) = max_side.filter(|&max| width.max(height) > max) else {
        return Ok(Prepared { jpeg: original, scale: 1.0 });
    };

    let resized = image::load_from_memory_with_format(&original, ImageFormat::Jpeg)
        .map_err(|e| fail(&e))?
        .resize(max_side, max_side, FilterType::Triangle);
    let mut encoded = Vec::new();
    resized.write_with_encoder(JpegEncoder::new_with_quality(&mut encoded, 92)).map_err(|e| fail(&e))?;

    let scale = f64::from(resized.width()) / f64::from(width);
    let source = Jpeg::from_bytes(original.into()).map_err(|e| fail(&e))?;
    let mut output = Jpeg::from_bytes(encoded.into()).map_err(|e| fail(&e))?;
    let metadata = source.segments().iter().filter(|s| is_metadata(s)).cloned();
    output.segments_mut().splice(0..0, metadata);
    Ok(Prepared { jpeg: output.encoder().bytes().to_vec(), scale })
}

fn is_metadata(segment: &JpegSegment) -> bool {
    segment.marker() == markers::APP1
        || (segment.marker() == markers::APP2 && segment.contents().starts_with(b"ICC_PROFILE\0"))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// EXIF minimal: GPS saja, little-endian.
    fn exif_segment(lat: (u32, u8), lon: (u32, u8)) -> Vec<u8> {
        let mut t = b"Exif\0\0II\x2a\0\x08\0\0\0".to_vec();
        let entry = |t: &mut Vec<u8>, tag: u16, kind: u16, count: u32, value: [u8; 4]| {
            t.extend(tag.to_le_bytes());
            t.extend(kind.to_le_bytes());
            t.extend(count.to_le_bytes());
            t.extend(value);
        };
        t.extend(1u16.to_le_bytes());
        entry(&mut t, 0x8825, 4, 1, 26u32.to_le_bytes());
        t.extend([0; 4]);
        t.extend(4u16.to_le_bytes());
        entry(&mut t, 1, 2, 2, [lat.1, 0, 0, 0]);
        entry(&mut t, 2, 5, 3, 80u32.to_le_bytes());
        entry(&mut t, 3, 2, 2, [lon.1, 0, 0, 0]);
        entry(&mut t, 4, 5, 3, 104u32.to_le_bytes());
        t.extend([0; 4]);
        for degrees in [lat.0, lon.0] {
            for (num, den) in [(degrees, 1u32), (30, 1), (0, 1)] {
                t.extend(num.to_le_bytes());
                t.extend(den.to_le_bytes());
            }
        }
        t
    }

    pub fn write_photo(path: &Path, size: (u32, u32), gps: Option<((u32, u8), (u32, u8))>) {
        let mut jpeg = Vec::new();
        image::RgbImage::from_fn(size.0, size.1, |x, y| image::Rgb([x as u8, y as u8, 90]))
            .write_with_encoder(JpegEncoder::new(&mut jpeg))
            .unwrap();
        let mut jpeg = Jpeg::from_bytes(jpeg.into()).unwrap();
        if let Some((lat, lon)) = gps {
            let xmp = b"http://ns.adobe.com/xap/1.0/\0<drone-dji:RelativeAltitude/>";
            for contents in [xmp.to_vec(), exif_segment(lat, lon)] {
                jpeg.segments_mut().insert(0, JpegSegment::new_with_contents(markers::APP1, contents.into()));
            }
        }
        fs::write(path, jpeg.encoder().bytes()).unwrap();
    }

    #[test]
    fn scans_gps_and_utm_zone() {
        let tmp = tempfile::tempdir().unwrap();
        write_photo(&tmp.path().join("a.JPG"), (40, 30), Some(((6, b'S'), (106, b'E'))));
        write_photo(&tmp.path().join("b.jpeg"), (40, 30), Some(((6, b'S'), (107, b'E'))));
        write_photo(&tmp.path().join("nol.jpg"), (40, 30), None);
        fs::write(tmp.path().join("rusak.jpg"), "bukan foto").unwrap();
        fs::write(tmp.path().join("video.mp4"), "").unwrap();
        fs::create_dir(tmp.path().join("folder.jpg")).unwrap();

        assert_eq!(gps(&tmp.path().join("a.JPG")), Some((-6.5, 106.5)));
        let scan = scan(tmp.path()).unwrap();
        assert_eq!((scan.photos, scan.ignored_files), (4, 1));
        assert_eq!(scan.without_gps, ["nol.jpg", "rusak.jpg"]);
        assert_eq!(scan.utm_epsg, Some(32748));
    }

    #[test]
    fn picks_utm_zone() {
        assert_eq!(utm_epsg(1.1, 104.0), 32648); // Batam
        assert_eq!(utm_epsg(-8.7, 115.2), 32750); // Denpasar
        assert_eq!(utm_epsg(0.0, 180.0), 32660);
    }

    #[test]
    fn resize_keeps_metadata() {
        let tmp = tempfile::tempdir().unwrap();
        let (source, output) = (tmp.path().join("a.jpg"), tmp.path().join("b.jpg"));
        write_photo(&source, (400, 300), Some(((6, b'S'), (106, b'E'))));

        let small = prepare(&source, Some(200)).unwrap();
        assert_eq!(small.scale, 0.5);
        fs::write(&output, &small.jpeg).unwrap();
        assert_eq!(image::image_dimensions(&output).unwrap(), (200, 150));
        assert_eq!(gps(&output), Some((-6.5, 106.5)));
        let app1 = |p: &Path| -> Vec<_> {
            let jpeg = Jpeg::from_bytes(fs::read(p).unwrap().into()).unwrap();
            jpeg.segments().iter().filter(|s| s.marker() == markers::APP1).map(|s| s.contents().clone()).collect()
        };
        assert_eq!(app1(&source), app1(&output));
        assert_eq!(app1(&output).len(), 2);

        for max in [None, Some(400)] {
            let same = prepare(&source, max).unwrap();
            assert_eq!((same.scale, same.jpeg), (1.0, fs::read(&source).unwrap()));
        }
    }
}
