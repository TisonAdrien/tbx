//! Perceptual image similarity grouping (`tbx img similar`).
//!
//! Images are reduced to a 64-bit perceptual hash (dHash or pHash) and grouped
//! by Hamming distance. The first file of each group in sorted path order is
//! kept; later members are reported as duplicates and can optionally be moved
//! into a directory with `--move-to DIR --apply`.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context as _, Result};
use clap::{Args, ValueEnum};
use image::{DynamicImage, GrayImage, ImageFormat};
use serde_json::{json, Value};
use tbx_core::{json_ok, Context, Tool};
use walkdir::WalkDir;

const HASH_BITS: u32 = 64;
const SIMILARITY_SCHEMA: &str = "tbx.img.similar/1";

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimilarAlgo {
    Dhash,
    Phash,
}

impl SimilarAlgo {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dhash => "dhash",
            Self::Phash => "phash",
        }
    }

    fn hash(self, image: &DynamicImage) -> u64 {
        let gray = image.to_luma8();
        match self {
            Self::Dhash => dhash(&gray),
            Self::Phash => phash(&gray),
        }
    }
}

#[derive(Args, Debug, Clone)]
pub struct ImgSimilarArgs {
    /// Image files or directories to scan
    #[arg(required = true, value_name = "PATHS")]
    pub paths: Vec<PathBuf>,

    /// Recurse into subdirectories
    #[arg(short, long)]
    pub recursive: bool,

    /// Maximum Hamming distance for images to be grouped (0-64)
    #[arg(long, default_value_t = 8, value_name = "BITS")]
    pub threshold: u32,

    /// Perceptual hash algorithm
    #[arg(long, value_enum, default_value = "dhash")]
    pub algo: SimilarAlgo,

    /// Move duplicate files into DIR (requires --apply; the first file stays)
    #[arg(long, value_name = "DIR")]
    pub move_to: Option<PathBuf>,

    /// Actually move duplicates to --move-to (otherwise preview only)
    #[arg(long)]
    pub apply: bool,

    /// Overwrite existing files at the destination when moving
    #[arg(long)]
    pub overwrite: bool,
}

pub struct ImgSimilarTool {
    pub args: ImgSimilarArgs,
}

impl Tool for ImgSimilarTool {
    fn name(&self) -> &'static str {
        "img similar"
    }

    fn description(&self) -> &'static str {
        "Group perceptually similar images with dHash or pHash"
    }

    fn run(&self, ctx: &Context) -> Result<()> {
        similar(&self.args, ctx)
    }
}

// ---------------------------------------------------------------------------
// Perceptual hashes
// ---------------------------------------------------------------------------

/// Difference hash: resize to 9x8 grayscale and record whether each pixel is
/// brighter than its right neighbor (64 bits, row-major).
pub fn dhash(gray: &GrayImage) -> u64 {
    let small = image::imageops::resize(gray, 9, 8, image::imageops::FilterType::Triangle);
    let mut hash = 0u64;
    for y in 0..8u32 {
        for x in 0..8u32 {
            let left = small.get_pixel(x, y)[0];
            let right = small.get_pixel(x + 1, y)[0];
            hash <<= 1;
            if left > right {
                hash |= 1;
            }
        }
    }
    hash
}

/// Perceptual hash: resize to 32x32 grayscale, compute the top-left 8x8 block
/// of the 2D DCT-II, and compare every coefficient with the median of the 63
/// non-DC coefficients (64 bits including the DC sign bit).
pub fn phash(gray: &GrayImage) -> u64 {
    let small = image::imageops::resize(gray, 32, 32, image::imageops::FilterType::Triangle);
    let mut coefficients = [0f64; 64];
    for v in 0..8u32 {
        for u in 0..8u32 {
            let mut sum = 0f64;
            for y in 0..32u32 {
                let cos_v = (((2 * y + 1) as f64 * v as f64 * std::f64::consts::PI) / 64.0).cos();
                for x in 0..32u32 {
                    let cos_u =
                        (((2 * x + 1) as f64 * u as f64 * std::f64::consts::PI) / 64.0).cos();
                    sum += f64::from(small.get_pixel(x, y)[0]) * cos_u * cos_v;
                }
            }
            let alpha = if u == 0 && v == 0 { 1.0 } else { 2.0 };
            coefficients[(v * 8 + u) as usize] = alpha * sum / 4.0;
        }
    }
    let mut sorted: Vec<f64> = coefficients[1..].to_vec();
    sorted.sort_by(|first, second| {
        first
            .partial_cmp(second)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let median = sorted[sorted.len() / 2];
    let mut hash = 0u64;
    for coefficient in coefficients {
        hash <<= 1;
        if coefficient > median {
            hash |= 1;
        }
    }
    hash
}

pub fn hamming(first: u64, second: u64) -> u32 {
    (first ^ second).count_ones()
}

fn hash_hex(hash: u64) -> String {
    format!("{hash:016x}")
}

// ---------------------------------------------------------------------------
// Scanning and grouping
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ImageEntry {
    path: PathBuf,
    bytes: u64,
    width: u32,
    height: u32,
    format: &'static str,
    hash: u64,
}

fn image_format_name(format: ImageFormat) -> Option<&'static str> {
    match format {
        ImageFormat::Png => Some("png"),
        ImageFormat::Jpeg => Some("jpeg"),
        ImageFormat::Gif => Some("gif"),
        ImageFormat::Bmp => Some("bmp"),
        ImageFormat::Tiff => Some("tiff"),
        ImageFormat::WebP => Some("webp"),
        ImageFormat::Ico => Some("ico"),
        _ => None,
    }
}

fn scan_paths(paths: &[PathBuf], recursive: bool, warnings: &mut Vec<String>) -> BTreeSet<PathBuf> {
    let mut files = BTreeSet::new();
    for path in paths {
        if !path.exists() {
            warnings.push(format!("{}: path does not exist", path.display()));
            continue;
        }
        if path.is_file() {
            files.insert(path.clone());
            continue;
        }
        if !path.is_dir() {
            warnings.push(format!("{}: not a file or directory", path.display()));
            continue;
        }
        let walker = if recursive {
            WalkDir::new(path)
        } else {
            WalkDir::new(path).max_depth(1)
        };
        for entry in walker {
            match entry {
                Ok(entry) => {
                    if entry.file_type().is_file() {
                        files.insert(entry.path().to_path_buf());
                    }
                }
                Err(error) => warnings.push(format!("{}: {error}", path.display())),
            }
        }
    }
    files
}

fn read_entry(path: &Path, algo: SimilarAlgo) -> Result<ImageEntry> {
    let bytes = fs::metadata(path)
        .with_context(|| format!("failed to stat {}", path.display()))?
        .len();
    let reader = image::ImageReader::open(path)
        .with_context(|| format!("failed to open image {}", path.display()))?;
    let reader = reader
        .with_guessed_format()
        .with_context(|| format!("failed to detect the image format of {}", path.display()))?;
    let format = reader
        .format()
        .ok_or_else(|| anyhow!("unrecognized image format"))?;
    let format_name =
        image_format_name(format).ok_or_else(|| anyhow!("unsupported image format {format:?}"))?;
    let image = reader
        .decode()
        .with_context(|| format!("failed to decode image {}", path.display()))?;
    let width = image.width();
    let height = image.height();
    if width == 0 || height == 0 {
        bail!("image has zero dimensions");
    }
    let hash = algo.hash(&image);
    Ok(ImageEntry {
        path: path.to_path_buf(),
        bytes,
        width,
        height,
        format: format_name,
        hash,
    })
}

/// Group entry indices with union-find. Components are ordered by their
/// smallest index (which is the first path in sorted order), and members are
/// sorted by index. Single-image components are omitted.
fn build_groups(entries: &[ImageEntry], threshold: u32) -> Vec<Vec<usize>> {
    fn find(parent: &mut [usize], mut index: usize) -> usize {
        while parent[index] != index {
            parent[index] = parent[parent[index]];
            index = parent[index];
        }
        index
    }
    fn union(parent: &mut [usize], first: usize, second: usize) {
        let first = find(parent, first);
        let second = find(parent, second);
        if first != second {
            let (low, high) = if first < second {
                (first, second)
            } else {
                (second, first)
            };
            parent[high] = low;
        }
    }

    let mut parent: Vec<usize> = (0..entries.len()).collect();
    for first in 0..entries.len() {
        for second in (first + 1)..entries.len() {
            if hamming(entries[first].hash, entries[second].hash) <= threshold {
                union(&mut parent, first, second);
            }
        }
    }
    let mut components: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for index in 0..entries.len() {
        let root = find(&mut parent, index);
        components.entry(root).or_default().push(index);
    }
    components
        .into_values()
        .filter(|members| members.len() > 1)
        .collect()
}

// ---------------------------------------------------------------------------
// Output and move planning
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct MemberOutcome {
    index: usize,
    status: &'static str,
    target: Option<PathBuf>,
    error: Option<String>,
}

#[derive(Debug, Clone)]
struct GroupOutcome {
    members: Vec<MemberOutcome>,
}

fn report_only_outcomes(groups: &[Vec<usize>]) -> Vec<GroupOutcome> {
    groups
        .iter()
        .map(|members| GroupOutcome {
            members: members
                .iter()
                .enumerate()
                .map(|(position, index)| MemberOutcome {
                    index: *index,
                    status: if position == 0 { "kept" } else { "reported" },
                    target: None,
                    error: None,
                })
                .collect(),
        })
        .collect()
}

fn count_status(outcomes: &[GroupOutcome], status: &str) -> usize {
    outcomes
        .iter()
        .flat_map(|group| group.members.iter())
        .filter(|member| member.status == status)
        .count()
}

fn group_json(
    algo: SimilarAlgo,
    threshold: u32,
    entries: &[ImageEntry],
    outcome: &GroupOutcome,
    warnings: &[String],
) -> Value {
    let representative = &entries[outcome.members[0].index];
    let files: Vec<Value> = outcome
        .members
        .iter()
        .enumerate()
        .map(|(position, member)| {
            let entry = &entries[member.index];
            let mut item = json!({
                "path": entry.path.to_string_lossy(),
                "hash": hash_hex(entry.hash),
                "distance": hamming(representative.hash, entry.hash),
                "dimensions": {"width": entry.width, "height": entry.height},
                "bytes": entry.bytes,
                "format": entry.format,
                "role": if position == 0 { "keep" } else { "duplicate" },
                "status": member.status,
            });
            if let Some(target) = &member.target {
                item["target"] = json!(target.to_string_lossy());
            }
            if let Some(error) = &member.error {
                item["error"] = json!(error);
            }
            item
        })
        .collect();
    json!({
        "operation": "similar",
        "schema": SIMILARITY_SCHEMA,
        "algorithm": algo.as_str(),
        "threshold": threshold,
        "hash": hash_hex(representative.hash),
        "size": outcome.members.len(),
        "dimensions": {"width": representative.width, "height": representative.height},
        "files": files,
        "warnings": warnings,
    })
}

fn paths_same_existing(first: &Path, second: &Path) -> bool {
    match (fs::canonicalize(first), fs::canonicalize(second)) {
        (Ok(first), Ok(second)) => first == second,
        _ => false,
    }
}

fn split_name(file_name: &OsStr) -> (OsString, OsString) {
    let path = Path::new(file_name);
    match (path.file_stem(), path.extension()) {
        (Some(stem), Some(extension)) => {
            let mut suffix = OsString::from(".");
            suffix.push(extension);
            (stem.to_os_string(), suffix)
        }
        _ => (file_name.to_os_string(), OsString::new()),
    }
}

/// Decide where a duplicate would be moved. Names colliding with an earlier
/// move in the same run get `-1`, `-2`, ... suffixes; files already present at
/// the destination are conflicts unless `--overwrite` is given.
fn plan_target(
    destination: &Path,
    source: &Path,
    reserved: &mut HashSet<PathBuf>,
    overwrite: bool,
) -> (PathBuf, &'static str) {
    let file_name = source
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_else(|| OsString::from("image"));
    let (stem, extension) = split_name(&file_name);
    let mut counter: u32 = 0;
    loop {
        let candidate_name = if counter == 0 {
            file_name.clone()
        } else {
            let mut name = stem.clone();
            name.push(format!("-{counter}"));
            name.push(&extension);
            name
        };
        let candidate = destination.join(candidate_name);
        if reserved.contains(&candidate) {
            counter += 1;
            continue;
        }
        if paths_same_existing(source, &candidate) {
            reserved.insert(candidate.clone());
            return (candidate, "in_place");
        }
        if let Ok(metadata) = fs::symlink_metadata(&candidate) {
            if metadata.is_dir() {
                reserved.insert(candidate.clone());
                return (candidate, "conflict");
            }
            if !overwrite {
                reserved.insert(candidate.clone());
                return (candidate, "conflict");
            }
        }
        reserved.insert(candidate.clone());
        return (candidate, "planned");
    }
}

fn plan_move_outcomes(
    entries: &[ImageEntry],
    groups: &[Vec<usize>],
    destination: &Path,
    overwrite: bool,
) -> Vec<GroupOutcome> {
    let mut reserved = HashSet::new();
    groups
        .iter()
        .map(|members| GroupOutcome {
            members: members
                .iter()
                .enumerate()
                .map(|(position, index)| {
                    if position == 0 {
                        MemberOutcome {
                            index: *index,
                            status: "kept",
                            target: None,
                            error: None,
                        }
                    } else {
                        let (target, status) = plan_target(
                            destination,
                            &entries[*index].path,
                            &mut reserved,
                            overwrite,
                        );
                        MemberOutcome {
                            index: *index,
                            status,
                            target: Some(target),
                            error: None,
                        }
                    }
                })
                .collect(),
        })
        .collect()
}

fn move_file(source: &Path, target: &Path) -> Result<()> {
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
    }
    match fs::rename(source, target) {
        Ok(()) => Ok(()),
        Err(_) => {
            fs::copy(source, target).with_context(|| {
                format!(
                    "failed to copy {} to {}",
                    source.display(),
                    target.display()
                )
            })?;
            fs::remove_file(source).with_context(|| {
                format!("failed to remove {} after copying it", source.display())
            })?;
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Command
// ---------------------------------------------------------------------------

fn similar(args: &ImgSimilarArgs, ctx: &Context) -> Result<()> {
    if args.threshold > HASH_BITS {
        bail!(
            "--threshold must be between 0 and {HASH_BITS} (got {})",
            args.threshold
        );
    }
    if let Some(destination) = &args.move_to {
        if destination.exists() && !destination.is_dir() {
            bail!("--move-to '{}' is not a directory", destination.display());
        }
    }

    let mut warnings = Vec::new();
    let files = scan_paths(&args.paths, args.recursive, &mut warnings);
    let mut entries = Vec::new();
    for path in files {
        match read_entry(&path, args.algo) {
            Ok(entry) => entries.push(entry),
            Err(error) => warnings.push(format!("{}: {error:#}", path.display())),
        }
    }

    let groups = build_groups(&entries, args.threshold);
    let applied = args.apply && !ctx.dry_run;

    if args.move_to.is_none() && args.apply {
        warnings.push(
            "no --move-to directory was given; --apply is report-only and no files were moved"
                .to_string(),
        );
    }

    let mut outcomes = if groups.is_empty() {
        Vec::new()
    } else if let Some(destination) = &args.move_to {
        plan_move_outcomes(&entries, &groups, destination, args.overwrite)
    } else {
        report_only_outcomes(&groups)
    };

    if applied {
        if let Some(destination) = &args.move_to {
            let has_planned = outcomes
                .iter()
                .flat_map(|group| group.members.iter())
                .any(|member| member.status == "planned");
            if has_planned {
                fs::create_dir_all(destination)
                    .with_context(|| format!("failed to create {}", destination.display()))?;
            }
            for group in &mut outcomes {
                for member in &mut group.members {
                    if member.status != "planned" {
                        continue;
                    }
                    let source = entries[member.index].path.clone();
                    let target = member
                        .target
                        .clone()
                        .expect("planned move must have a target");
                    match move_file(&source, &target) {
                        Ok(()) => member.status = "moved",
                        Err(error) => {
                            member.status = "error";
                            member.error = Some(format!("{error:#}"));
                        }
                    }
                }
            }
        }
    }

    let moved_count = count_status(&outcomes, "moved");
    let planned_count = count_status(&outcomes, "planned");
    let conflict_count = count_status(&outcomes, "conflict");
    let in_place_count = count_status(&outcomes, "in_place");
    let error_count = count_status(&outcomes, "error");

    if ctx.json {
        for outcome in &outcomes {
            let value = group_json(args.algo, args.threshold, &entries, outcome, &warnings);
            json_ok(&value);
        }
    } else {
        for warning in &warnings {
            ctx.say(&format!("warning: {warning}"));
        }
        if entries.is_empty() {
            ctx.say("No images found.");
        } else if outcomes.is_empty() {
            ctx.say(&format!(
                "No similar images found above threshold {} (algorithm {}).",
                args.threshold,
                args.algo.as_str()
            ));
            if let Some(destination) = &args.move_to {
                if args.apply && ctx.dry_run {
                    preview_note(ctx);
                }
                ctx.say(&format!(
                    "Preview only: no files were moved. Nothing would be moved to {}.",
                    destination.display()
                ));
            }
        } else {
            for (group_number, outcome) in outcomes.iter().enumerate() {
                let representative = &entries[outcome.members[0].index];
                ctx.say(&format!(
                    "Similar group {} ({} file(s), {} {}, threshold {}):",
                    group_number + 1,
                    outcome.members.len(),
                    args.algo.as_str(),
                    hash_hex(representative.hash),
                    args.threshold
                ));
                for member in &outcome.members {
                    let entry = &entries[member.index];
                    let distance = hamming(representative.hash, entry.hash);
                    let dimensions = format!("{}x{}", entry.width, entry.height);
                    match member.status {
                        "kept" => ctx.say(&format!(
                            "  [kept] {} (distance {distance}, {dimensions}, {} bytes)",
                            entry.path.display(),
                            entry.bytes
                        )),
                        "reported" => ctx.say(&format!(
                            "  [duplicate] {} (distance {distance}, {dimensions}, {} bytes)",
                            entry.path.display(),
                            entry.bytes
                        )),
                        "planned" => ctx.say(&format!(
                            "  [planned] {} -> {} (distance {distance})",
                            entry.path.display(),
                            member
                                .target
                                .as_deref()
                                .map(|path| path.display().to_string())
                                .unwrap_or_default()
                        )),
                        "moved" => ctx.say(&format!(
                            "  [moved] {} -> {} (distance {distance})",
                            entry.path.display(),
                            member
                                .target
                                .as_deref()
                                .map(|path| path.display().to_string())
                                .unwrap_or_default()
                        )),
                        "conflict" => ctx.say(&format!(
                            "  [conflict] {} -> {} (destination exists; use --overwrite)",
                            entry.path.display(),
                            member
                                .target
                                .as_deref()
                                .map(|path| path.display().to_string())
                                .unwrap_or_default()
                        )),
                        "in_place" => ctx.say(&format!(
                            "  [in-place] {} (already in the destination directory)",
                            entry.path.display()
                        )),
                        "error" => ctx.say(&format!(
                            "  [error] {} -> {}: {}",
                            entry.path.display(),
                            member
                                .target
                                .as_deref()
                                .map(|path| path.display().to_string())
                                .unwrap_or_default(),
                            member.error.as_deref().unwrap_or("move failed")
                        )),
                        other => ctx.say(&format!(
                            "  [{other}] {} (distance {distance})",
                            entry.path.display()
                        )),
                    }
                }
            }
            if let Some(destination) = &args.move_to {
                if applied {
                    ctx.say(&format!(
                        "Moved {moved_count} file(s) to {} ({conflict_count} conflict(s), \
{in_place_count} already in place, {error_count} error(s)).",
                        destination.display()
                    ));
                } else {
                    if args.apply && ctx.dry_run {
                        preview_note(ctx);
                    }
                    ctx.say(&format!(
                        "Preview only: no files were moved. {planned_count} planned, \
{conflict_count} conflict(s). Use --apply to move duplicates."
                    ));
                }
            } else if args.apply {
                ctx.say("Report only: no files were moved.");
            } else {
                ctx.say(
                    "Preview only: nothing was modified. Use --apply with --move-to DIR to move duplicates.",
                );
            }
        }
    }

    if error_count > 0 {
        bail!("{error_count} file move(s) failed");
    }
    Ok(())
}

fn preview_note(ctx: &Context) {
    if !ctx.quiet {
        ctx.say("--apply is ignored because --dry-run is active; nothing will be moved.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{test_ctx, tmpdir};
    use image::RgbImage;

    fn gradient_image(width: u32, height: u32, reverse: bool) -> DynamicImage {
        DynamicImage::ImageRgb8(RgbImage::from_fn(width, height, |x, _y| {
            let mut value = if width <= 1 {
                0
            } else {
                (x * 255 / (width - 1)) as u8
            };
            if reverse {
                value = 255 - value;
            }
            image::Rgb([value, value, value])
        }))
    }

    fn checker_image(width: u32, height: u32) -> DynamicImage {
        let cell_x = (width / 8).max(1);
        let cell_y = (height / 8).max(1);
        DynamicImage::ImageRgb8(RgbImage::from_fn(width, height, |x, y| {
            let value = if ((x / cell_x) + (y / cell_y)) % 2 == 0 {
                0
            } else {
                255
            };
            image::Rgb([value, value, value])
        }))
    }

    fn textured_image(width: u32, height: u32) -> DynamicImage {
        DynamicImage::ImageRgb8(RgbImage::from_fn(width, height, |x, y| {
            let xf = x as f32 / width.max(1) as f32;
            let yf = y as f32 / height.max(1) as f32;
            let value = 128.0
                + 25.0 * (xf * 6.0 + yf * 2.0).sin()
                + 20.0 * (yf * 7.0 - xf * 3.0).cos()
                + 15.0 * ((xf + yf) * 13.0).sin()
                + 10.0 * (xf * 17.0).cos()
                + 10.0 * (yf * 15.0).sin();
            let value = value.clamp(0.0, 255.0) as u8;
            image::Rgb([value, value, value])
        }))
    }

    fn jpeg_roundtrip(image: &DynamicImage) -> DynamicImage {
        let rgb = image.to_rgb8();
        let mut bytes = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 85);
        encoder.encode_image(&rgb).unwrap();
        image::load_from_memory_with_format(&bytes, ImageFormat::Jpeg).unwrap()
    }

    fn test_entry(path: &str, hash: u64) -> ImageEntry {
        ImageEntry {
            path: PathBuf::from(path),
            bytes: 10,
            width: 10,
            height: 10,
            format: "png",
            hash,
        }
    }

    #[test]
    fn dhash_handles_gradients_and_near_duplicates() {
        let forward = gradient_image(64, 64, false);
        let reverse = gradient_image(64, 64, true);
        let forward_hash = dhash(&forward.to_luma8());
        let reverse_hash = dhash(&reverse.to_luma8());
        assert_eq!(forward_hash, 0);
        assert_eq!(reverse_hash, u64::MAX);
        assert_eq!(hamming(forward_hash, reverse_hash), 64);

        let resized = DynamicImage::ImageLuma8(image::imageops::resize(
            &forward.to_luma8(),
            48,
            48,
            image::imageops::FilterType::Triangle,
        ));
        assert!(hamming(forward_hash, dhash(&resized.to_luma8())) <= 2);
        let recompressed = jpeg_roundtrip(&forward);
        assert!(hamming(forward_hash, dhash(&recompressed.to_luma8())) <= 8);

        let checker = checker_image(64, 64);
        assert!(hamming(forward_hash, dhash(&checker.to_luma8())) > 8);
    }

    #[test]
    fn phash_handles_near_duplicates() {
        let textured = textured_image(128, 96);
        let hash = phash(&textured.to_luma8());

        let resized = DynamicImage::ImageLuma8(image::imageops::resize(
            &textured.to_luma8(),
            64,
            48,
            image::imageops::FilterType::Triangle,
        ));
        let resized_distance = hamming(hash, phash(&resized.to_luma8()));
        assert!(resized_distance <= 8, "resized distance {resized_distance}");

        let recompressed = jpeg_roundtrip(&textured);
        let jpeg_distance = hamming(hash, phash(&recompressed.to_luma8()));
        assert!(jpeg_distance <= 8, "jpeg distance {jpeg_distance}");

        let mut inverted = textured.clone();
        inverted.invert();
        let invert_distance = hamming(hash, phash(&inverted.to_luma8()));
        assert!(invert_distance > 8, "inverted distance {invert_distance}");

        let checker = checker_image(64, 64);
        let checker_distance = hamming(hash, phash(&checker.to_luma8()));
        assert!(checker_distance > 8, "checker distance {checker_distance}");
    }

    #[test]
    fn groups_are_ordered_and_keep_first_path() {
        let entries = vec![
            test_entry("a.png", 0),
            test_entry("b.png", 1),
            test_entry("c.png", u64::MAX),
            test_entry("d.png", u64::MAX - 1),
        ];
        let groups = build_groups(&entries, 4);
        assert_eq!(groups, vec![vec![0, 1], vec![2, 3]]);

        let outcomes = report_only_outcomes(&groups);
        assert_eq!(outcomes[0].members[0].status, "kept");
        assert_eq!(outcomes[0].members[1].status, "reported");
        assert_eq!(outcomes[0].members[0].index, 0);

        let value = group_json(SimilarAlgo::Dhash, 4, &entries, &outcomes[0], &[]);
        assert_eq!(value["operation"], "similar");
        assert_eq!(value["algorithm"], "dhash");
        assert_eq!(value["hash"], "0000000000000000");
        assert_eq!(value["size"], 2);
        assert_eq!(value["files"][0]["role"], "keep");
        assert_eq!(value["files"][1]["role"], "duplicate");
        assert_eq!(value["files"][1]["distance"], 1);
        assert_eq!(value["files"][1]["hash"], "0000000000000001");
        assert_eq!(value["files"][1]["dimensions"]["width"], 10);
        assert_eq!(value["files"][1]["bytes"], 10);
    }

    #[test]
    fn scan_paths_respects_recursive_flag() {
        let dir = tmpdir("img-similar-scan");
        let nested = dir.join("nested");
        fs::create_dir_all(&nested).unwrap();
        fs::write(dir.join("top.png"), b"x").unwrap();
        fs::write(nested.join("deep.png"), b"y").unwrap();

        let mut warnings = Vec::new();
        let shallow = scan_paths(std::slice::from_ref(&dir), false, &mut warnings);
        assert_eq!(shallow.len(), 1);
        assert!(shallow.contains(&dir.join("top.png")));
        assert!(warnings.is_empty());

        let deep = scan_paths(std::slice::from_ref(&dir), true, &mut warnings);
        assert_eq!(deep.len(), 2);
        assert!(deep.contains(&nested.join("deep.png")));

        let missing = scan_paths(&[dir.join("missing")], false, &mut warnings);
        assert!(missing.is_empty());
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn move_preview_apply_and_report_only() {
        let dir = tmpdir("img-similar-move");
        let images = dir.join("images");
        fs::create_dir_all(&images).unwrap();
        let forward = gradient_image(64, 64, false);
        forward.save(images.join("a.png")).unwrap();
        forward.save(images.join("b.png")).unwrap();
        gradient_image(64, 64, true)
            .save(images.join("c.png"))
            .unwrap();

        let preview_args = ImgSimilarArgs {
            paths: vec![images.clone()],
            recursive: false,
            threshold: 8,
            algo: SimilarAlgo::Dhash,
            move_to: Some(dir.join("duplicates")),
            apply: false,
            overwrite: false,
        };
        ImgSimilarTool {
            args: preview_args.clone(),
        }
        .run(&test_ctx())
        .unwrap();
        assert!(images.join("b.png").exists());
        assert!(!dir.join("duplicates").exists());

        let apply_args = ImgSimilarArgs {
            apply: true,
            ..preview_args
        };
        ImgSimilarTool { args: apply_args }
            .run(&test_ctx())
            .unwrap();
        assert!(images.join("a.png").exists());
        assert!(!images.join("b.png").exists());
        assert!(images.join("c.png").exists());
        assert!(dir.join("duplicates").join("b.png").exists());

        // Recreate the duplicate and use --apply without --move-to: report only.
        forward.save(images.join("b.png")).unwrap();
        let report_args = ImgSimilarArgs {
            paths: vec![images.clone()],
            recursive: false,
            threshold: 8,
            algo: SimilarAlgo::Dhash,
            move_to: None,
            apply: true,
            overwrite: false,
        };
        ImgSimilarTool { args: report_args }
            .run(&test_ctx())
            .unwrap();
        assert!(images.join("b.png").exists());
    }

    #[test]
    fn destination_conflicts_suffixes_and_in_place() {
        let dir = tmpdir("img-similar-target");
        let destination = dir.join("dest");
        let other = dir.join("other");
        fs::create_dir_all(&destination).unwrap();
        fs::create_dir_all(&other).unwrap();
        let first = other.join("b.png");
        let second = other.join("sub").join("b.png");
        fs::create_dir_all(second.parent().unwrap()).unwrap();
        fs::write(&first, b"one").unwrap();
        fs::write(&second, b"two").unwrap();
        fs::write(destination.join("b.png"), b"existing").unwrap();

        let mut reserved = HashSet::new();
        let (target, status) = plan_target(&destination, &first, &mut reserved, false);
        assert_eq!(target, destination.join("b.png"));
        assert_eq!(status, "conflict");

        let mut reserved = HashSet::new();
        let (first_target, first_status) = plan_target(&destination, &first, &mut reserved, true);
        assert_eq!(first_target, destination.join("b.png"));
        assert_eq!(first_status, "planned");
        let (second_target, second_status) =
            plan_target(&destination, &second, &mut reserved, true);
        assert_eq!(second_target, destination.join("b-1.png"));
        assert_eq!(second_status, "planned");

        let in_place_source = destination.join("a.png");
        fs::write(&in_place_source, b"here").unwrap();
        let mut reserved = HashSet::new();
        let (_, status) = plan_target(&destination, &in_place_source, &mut reserved, true);
        assert_eq!(status, "in_place");
    }

    #[test]
    fn missing_paths_and_invalid_threshold_do_not_panic() {
        let dir = tmpdir("img-similar-empty");
        let args = ImgSimilarArgs {
            paths: vec![dir.join("missing")],
            recursive: false,
            threshold: 8,
            algo: SimilarAlgo::Dhash,
            move_to: None,
            apply: false,
            overwrite: false,
        };
        ImgSimilarTool { args: args.clone() }
            .run(&test_ctx())
            .unwrap();

        let invalid = ImgSimilarArgs {
            threshold: 65,
            ..args
        };
        assert!(ImgSimilarTool { args: invalid }.run(&test_ctx()).is_err());
    }
}
