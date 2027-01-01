//! Image tools.

use clap::Subcommand;

pub mod resize;

/// Image subcommands.
#[derive(Subcommand, Debug)]
pub enum ImgCmd {
    /// Resize images in batch
    #[command(
        long_about = "Resize images in batch while preserving aspect ratio by default.\n\n\
        Supported formats: BMP, GIF (static), ICO, JPEG, PNG, TIFF, WebP (static).\n\n\
        Examples:\n  \
        tbx img resize --width 1200 -o ./out photos/              # preview\n  \
        tbx img resize --width 1200 -o ./out --apply photos/      # write to ./out\n  \
        tbx img resize --width 1200 --height 1200 --fit cover --apply -r photos/\n  \
        tbx img resize --width 800 --height 600 --fit fill --apply photo.jpg\n  \
        tbx img resize --width 800 --apply photo.jpg              # overwrite in place\n  \
        tbx img resize --width 800 --json photo.jpg               # JSONL preview\n\n\
        Safe by default: without --apply, only a preview is printed. The global \
        --dry-run flag always wins. Without --output, --apply overwrites source \
        files in place. With --output DIR, source files are never modified; name \
        collisions get -1, -2, ... suffixes.\n\
        --fit contain fits inside the box, --fit cover fills and crops, and \
        --fit fill stretches to the exact dimensions. --fit only applies when \
        both --width and --height are provided; with a single dimension the \
        aspect ratio is always preserved.\n\
        --json emits one JSON object per image: \
        {\"source\",\"target\",\"width\",\"height\",\"status\"}. \
        Errors are emitted as {\"source\",\"status\":\"error\",\"error\"}.\n\
        JPEG output is encoded at quality 90. EXIF orientation is applied; other \
        metadata is not preserved when pixels are rewritten. Animated GIF and \
        WebP files are reported as errors instead of being flattened."
    )]
    Resize(resize::ImgResizeArgs),
}
