//! The player against a fake terminal: a PTY whose master side answers the
//! Kitty graphics query the way kitty does. Media comes from libavfilter
//! test sources, so no fixture files are needed.

mod clips;
mod harness;
mod opening;
mod pictures;
mod playback;
mod recent;
mod saves;
mod screen;
mod session;
mod settings;
mod subtitles;
mod terminal;
