//! The files of a camera folder by their names: the parts of a recording, the file of the second lens, and the small
//! copy.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// A file of a recording or a shot, from [`group_files`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraFile {
    /// The file with the camera data. Open this one.
    pub path: PathBuf,
    /// The file with lens 1, when each lens has its own file (X3, ONE X2, ONE X).
    pub second_lens: Option<PathBuf>,
    /// The small copy that the camera writes next to a video.
    pub small_copy: Option<PathBuf>,
}

/// Groups the files of camera folders by their names, without a look into the files. Each group is one recording or one
/// shot. A long video has more than one file, in the order of the recording. The photos of an HDR bracket or a burst have
/// one group too: [`crate::Trailer::recording_mode`] tells which it is. Files with another extension than .insv, .insp and
/// .lrv are not in the result. A file that does not belong to another one is a group of one file, also a file with a name
/// that is not from the camera. The groups are in the order of their names.
pub fn group_files<P: AsRef<Path>>(files: &[P]) -> Vec<Vec<CameraFile>> {
    let files: BTreeSet<&Path> = files
        .iter()
        .map(AsRef::as_ref)
        .filter(|file| is_camera_file(file))
        .collect();
    let given = |file: PathBuf| files.get(&*file).copied();
    let second_lens = |file: &Path| second_lens_of(file).and_then(given);
    let small_copy = |file: &Path| small_copies_of(file).into_iter().flatten().find_map(given);
    // The files that belong to another file.
    let mut others = BTreeSet::new();
    for file in &files {
        others.extend(second_lens(file).into_iter().chain(small_copy(file)));
    }
    let next = |file: &Path| {
        let next = next_part_of(file).filter(|_| has_camera_name(file));
        next.and_then(given).filter(|next| !others.contains(next))
    };
    let main = || files.iter().copied().filter(|file| !others.contains(file));
    // Each later file with the file before it. `_99` and `_099` have the same next name: it belongs to the first of them.
    let mut later = BTreeMap::new();
    for file in main() {
        if let Some(next) = next(file) {
            later.entry(next).or_insert(file);
        }
    }
    let next = |file: &Path| next(file).filter(|next| later[next] == file);
    main()
        .filter(|file| !later.contains_key(file))
        .map(|first| {
            std::iter::successors(Some(first), |file| next(file))
                .map(|file| CameraFile {
                    path: file.into(),
                    second_lens: second_lens(file).map(Into::into),
                    small_copy: small_copy(file).map(Into::into),
                })
                .collect()
        })
        .collect()
}

fn is_camera_file(file: &Path) -> bool {
    let extension = file.extension().and_then(|extension| extension.to_str());
    extension.is_some_and(|extension| {
        ["insv", "insp", "lrv"]
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    })
}

/// Tells if the name is `<kind>_<date>_<time>_<two digits>_<number>`.
fn has_camera_name(file: &Path) -> bool {
    let Some(name) = file.file_stem().and_then(|name| name.to_str()) else {
        return false;
    };
    let parts: Vec<&str> = name.split('_').collect();
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    matches!(parts[..], [_, date, time, lens, number]
        if date.len() == 8 && time.len() == 6 && lens.len() == 2
            && [date, time, lens, number].into_iter().all(digits))
}

/// The next file of a split recording, by the names of the camera: only the last number of the name changes.
pub fn next_part_of(input: &Path) -> Option<PathBuf> {
    let (start, number) = input.file_stem()?.to_str()?.rsplit_once('_')?;
    let next = number.parse::<u32>().ok()?.checked_add(1)?;
    // The largest `u32` has 10 digits. `format!` does not permit a width of more than 65535.
    let width = Some(number.len()).filter(|&width| width <= 10)?;
    let extension = input.extension()?.to_str()?;
    Some(input.with_file_name(format!("{start}_{next:0width$}.{extension}")))
}

/// The file with the second lens, by the names of the camera: `VID_<date>_<time>_00_<number>.insv` has lens 0 and the
/// camera data, and `VID_<date>_<time>_10_<number>.insv` has lens 1.
pub fn second_lens_of(input: &Path) -> Option<PathBuf> {
    let name = input.file_name()?.to_str()?;
    let at = name.rfind("_00_")?;
    Some(input.with_file_name(format!("{}_10_{}", &name[..at], &name[at + 4..])))
}

/// The file with lens 0 of a `_10_` file, which has no trailer (see [`second_lens_of`]).
pub fn first_lens_of(path: &Path) -> Option<PathBuf> {
    let (start, end) = path.file_name()?.to_str()?.rsplit_once("_10_")?;
    Some(path.with_file_name(format!("{start}_00_{end}")))
}

/// The names that the small copy of `VID_<date>_<time>_00_<number>.insv` can have: `LRV_<date>_<time>_01_<number>.lrv`,
/// or `LRV_<date>_<time>_11_<number>.insv` from the cameras with one file for each lens.
pub fn small_copies_of(video: &Path) -> Option<[PathBuf; 2]> {
    let name = video.file_stem()?.to_str()?.strip_prefix("VID_")?;
    let (shot, number) = name.rsplit_once("_00_")?;
    let small =
        |lens, extension| video.with_file_name(format!("LRV_{shot}_{lens}_{number}.{extension}"));
    Some([small("01", "lrv"), small("11", "insv")])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The groups as one text for each file: `path`, `path+second lens` or `path~small copy`.
    fn groups(files: &[&str]) -> Vec<String> {
        let name = |file: &Path| file.to_str().unwrap().to_string();
        group_files(files)
            .iter()
            .map(|group| {
                let file = |file: &CameraFile| {
                    let second = file
                        .second_lens
                        .iter()
                        .map(|other| format!("+{}", name(other)));
                    let small = file
                        .small_copy
                        .iter()
                        .map(|other| format!("~{}", name(other)));
                    [name(&file.path)]
                        .into_iter()
                        .chain(second)
                        .chain(small)
                        .collect::<String>()
                };
                group.iter().map(file).collect::<Vec<_>>().join(" ")
            })
            .collect()
    }

    #[test]
    fn a_split_recording_a_bracket_and_a_photo_are_one_group_each() {
        let files = [
            "a/VID_20260101_100000_00_010.insv",
            "a/LRV_20260101_100000_01_010.lrv",
            "a/VID_20260101_100000_00_009.insv",
            "a/VID_20260101_110000_00_011.insv",
            "a/IMG_20260101_120000_00_012.insp",
            "a/IMG_20260101_120000_00_013.insp",
            "a/IMG_20260101_120000_00_014.insp",
            "a/IMG_20260101_130000_00_015.insp",
            "a/IMG_20260101_130000_00_015.jpg",
            "a/fileinfo_list.list",
        ];
        let want = [
            "a/IMG_20260101_120000_00_012.insp a/IMG_20260101_120000_00_013.insp a/IMG_20260101_120000_00_014.insp",
            "a/IMG_20260101_130000_00_015.insp",
            "a/VID_20260101_100000_00_009.insv \
             a/VID_20260101_100000_00_010.insv~a/LRV_20260101_100000_01_010.lrv",
            "a/VID_20260101_110000_00_011.insv",
        ];
        assert_eq!(groups(&files), want);
    }

    #[test]
    fn two_files_with_the_same_next_name_do_not_share_it() {
        let files = [
            "VID_20260101_100000_00_099.insv",
            "VID_20260101_100000_00_100.insv",
            "VID_20260101_100000_00_99.insv",
        ];
        let want = [
            "VID_20260101_100000_00_099.insv VID_20260101_100000_00_100.insv",
            "VID_20260101_100000_00_99.insv",
        ];
        assert_eq!(groups(&files), want);
    }

    #[test]
    fn the_file_of_the_second_lens_belongs_to_its_recording() {
        let files = [
            "VID_20260101_100000_00_001.insv",
            "VID_20260101_100000_10_001.insv",
            "LRV_20260101_100000_11_001.insv",
            "VID_20260101_100000_00_002.insv",
            "VID_20260101_100000_10_002.insv",
        ];
        let want = "VID_20260101_100000_00_001.insv+VID_20260101_100000_10_001.insv\
                    ~LRV_20260101_100000_11_001.insv \
                    VID_20260101_100000_00_002.insv+VID_20260101_100000_10_002.insv";
        assert_eq!(groups(&files), [want]);
    }

    #[test]
    fn a_file_without_its_recording_or_with_an_other_name_stays_alone() {
        let files = [
            "LRV_20260101_100000_01_001.lrv",
            "VID_20260101_100000_10_002.insv",
            "a/VID_20260101_100000_00_001.insv",
            "a/VID_20260101_100000_00_003.insv",
            "b/VID_20260101_100000_00_002.insv",
            "ride_1.insv",
            "ride_2.INSV",
            "ride_2.insv",
        ];
        assert_eq!(groups(&files), files);
        assert_eq!(groups(&["ride_1.insv", "ride_1.insv"]), ["ride_1.insv"]);
        // More digits than a number of the camera can have, and than `format!` permits.
        let long = format!("VID_20260101_100000_00_{}1.insv", "0".repeat(70_000));
        assert_eq!(groups(&[&long]), [&*long]);
        assert!(groups(&[]).is_empty());
    }
}
