//! The GPS track of a recording (trailer record 0x700) as a GPX file, as the "Export GPX file" option of Insta360
//! Studio.

use std::fmt::Write;

use crate::trailer::GpsFix;

/// The track points of a GPX file: the first fix of each second, in time order. The camera writes approximately 10
/// entries each second; Insta360 Studio writes one point for each second that has a fix.
///
/// Studio also smooths the positions (a median change of approximately 2 m). This function does not.
pub fn gps_track(fixes: &[GpsFix]) -> Vec<GpsFix> {
    let mut track = fixes.to_vec();
    track.sort_by_key(|t| t.time_s); // a stable sort: the first fix of a second stays first
    track.dedup_by_key(|t| t.time_s);
    track
}

/// A GPX 1.1 file with one track segment of the points. The file has no creation time, thus the same points give
/// the same file.
pub fn gpx(track: &[GpsFix]) -> String {
    let mut s = String::from(concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
        "<gpx creator=\"insta360-stitch\" version=\"1.1\" xmlns=\"http://www.topografix.com/GPX/1/1\">\n",
    ));
    if !track.is_empty() {
        let lat = || track.iter().map(|t| t.latitude);
        let lon = || track.iter().map(|t| t.longitude);
        let _ = writeln!(
            s,
            "  <metadata>\n    <bounds maxlat=\"{}\" maxlon=\"{}\" minlat=\"{}\" minlon=\"{}\"/>\n  </metadata>",
            lat().fold(f64::MIN, f64::max),
            lon().fold(f64::MIN, f64::max),
            lat().fold(f64::MAX, f64::min),
            lon().fold(f64::MAX, f64::min),
        );
    }
    s.push_str("  <trk>\n    <name>GPS track</name>\n    <trkseg>\n");
    for t in track {
        let _ = writeln!(
            s,
            "      <trkpt lat=\"{}\" lon=\"{}\">\n        <ele>{}</ele>\n        <time>{}</time>\n      </trkpt>",
            t.latitude,
            t.longitude,
            t.altitude_m,
            utc(t.time_s)
        );
    }
    s.push_str("    </trkseg>\n  </trk>\n</gpx>\n");
    s
}

/// The UTC time `YYYY-MM-DDTHH:MM:SSZ` of a Unix time (H. Hinnant, `civil_from_days`).
fn utc(time_s: u64) -> String {
    let (days, s) = ((time_s / 86_400) as i64, time_s % 86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fix(time_s: u64, latitude: f64, longitude: f64, altitude_m: f64) -> GpsFix {
        GpsFix {
            time_s,
            latitude,
            longitude,
            altitude_m,
        }
    }

    #[test]
    fn the_gps_track_has_the_first_fix_of_each_second() {
        // The camera writes approximately 10 entries each second, all with the same fix. Studio writes one point
        // for each second that has a fix. A second without a fix has no point.
        let fixes = [
            fix(100, 1.0, 2.0, 3.0),
            fix(100, 1.5, 2.5, 3.5),
            fix(101, 4.0, 5.0, 6.0),
            fix(103, 7.0, 8.0, 9.0),
            fix(103, 7.5, 8.5, 9.5),
        ];
        let track = gps_track(&fixes);
        assert_eq!(track, vec![fixes[0], fixes[2], fixes[3]]);
    }

    #[test]
    fn the_gpx_file_has_a_track_point_for_each_fix() {
        let track = [
            fix(1_764_578_483, 12.5, -3.25, 101.5),
            fix(951_782_400, -0.125, 45.0, -2.0),
        ];
        let want = r#"<?xml version="1.0" encoding="UTF-8"?>
<gpx creator="insta360-stitch" version="1.1" xmlns="http://www.topografix.com/GPX/1/1">
  <metadata>
    <bounds maxlat="12.5" maxlon="45" minlat="-0.125" minlon="-3.25"/>
  </metadata>
  <trk>
    <name>GPS track</name>
    <trkseg>
      <trkpt lat="12.5" lon="-3.25">
        <ele>101.5</ele>
        <time>2025-12-01T08:41:23Z</time>
      </trkpt>
      <trkpt lat="-0.125" lon="45">
        <ele>-2</ele>
        <time>2000-02-29T00:00:00Z</time>
      </trkpt>
    </trkseg>
  </trk>
</gpx>
"#;
        assert_eq!(gpx(&track), want);
    }
}
