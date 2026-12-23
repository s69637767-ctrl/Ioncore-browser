pub mod ai;
#[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
pub mod clipboard;
pub mod config;
pub mod embed;
pub mod filter;
pub mod font;
pub mod hints;
pub mod omnibox;
pub mod storage;
pub mod tabs;
pub mod ui;

pub mod bookmarks_html;

#[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
pub mod browser;
#[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
pub mod cef;
