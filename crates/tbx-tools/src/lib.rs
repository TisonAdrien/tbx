//! Implementations of individual `tbx` tools.

pub mod ai;
pub mod ai_check;
pub mod ai_extract;
pub mod ai_prompt;
pub mod archive;
pub mod audio;
pub mod batch;
pub mod checksum;
pub mod convert;
pub mod data;
pub mod dedupe;
pub mod doc;
pub mod doctor;
pub mod download;
pub mod einvoice;
pub mod extract;
pub mod hash;
pub mod hello;
pub mod img;
pub mod media;
pub mod meeting;
pub mod ocr;
pub mod pdf;
pub mod pdf_extra;
pub mod rename;
pub mod search;
pub mod serve;
pub mod util;
pub mod web;

// tbx-new-tool:modules

#[cfg(test)]
mod test_support;
