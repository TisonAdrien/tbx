use indicatif::{ProgressBar, ProgressStyle};

/// Build a styled progress bar for long-running operations.
pub fn progress_bar(len: u64) -> ProgressBar {
    let pb = ProgressBar::new(len);
    let style = ProgressStyle::with_template(
        "{spinner:.green} [{elapsed_precise}] [{bar:40.cyan/blue}] {pos}/{len} {msg}",
    )
    .expect("valid progress template")
    .progress_chars("█▉▊▋▌▍▎▏  ");
    pb.set_style(style);
    pb
}
