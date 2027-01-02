//! Bounded local media observations and stable fingerprints.
//! These facts do not confer device execution or application ownership authority.

/// What FFmpeg calls the source on its standard input. Linux reopens it by its
/// descriptor. Elsewhere FFmpeg reads the pipe or the file where it stands, so
/// a file is rewound before it is handed over; on Windows FFmpeg is a native
/// program, which knows nothing of `/proc`.
pub const FFMPEG_STDIN: &str = if cfg!(target_os = "linux") {
    "/proc/self/fd/0"
} else {
    "pipe:0"
};

pub mod artist_id;
pub mod artwork;
pub mod artwork_inventory;
pub mod audio_source;
pub mod bitmap;
pub mod container;
pub mod credits;
pub mod fingerprint;
pub mod format;
pub mod metadata;
pub mod pcm;
pub mod renditions;
pub mod timing;

// Held inputs and codec-specific facts share the same bounded media boundary.
pub mod held_source;
pub mod jpeg;
pub mod mpeg;
pub mod other_audio;
pub mod png;
