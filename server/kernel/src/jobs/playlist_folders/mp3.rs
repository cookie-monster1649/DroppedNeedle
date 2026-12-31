//! Fork: MP3 copies for the users the setting names (`mp3_users`), for
//! players that read only MP3 well (rekordbox and DJ gear).
//!
//! Every playlist file of theirs that is not already MP3 is converted once
//! to MP3 (320k CBR, 44.1 kHz, ID3v2.3 tags and the front cover) into
//! `<root>/.mp3-cache/<key>.mp3`. The key hashes the library path, size and
//! mtime, so an upgraded library file gets a fresh copy. Their playlist
//! folders then hardlink the copy instead of the library file; files that
//! are already MP3 still link the library. An entry whose copy is not made
//! yet is left out, a gap like an entry with no file, so a DJ library never
//! picks up a FLAC path that is later swapped for an MP3. Their folders
//! also keep order in M3U8 lists instead of numbered names (see [`super::tree`]).
//!
//! Copies are made inside the loop's tick for at most [`CONVERT_BUDGET`],
//! one ffmpeg at a time at lower CPU priority, and not while the root's
//! filesystem has less than [`FREE_FLOOR`] free. A copy that fails is not
//! retried until the server restarts. A full reconcile removes copies no
//! playlist wants any more. The cache sits under the root so its files can
//! be hardlinked into the user folders; as a dot folder, the reconcile and
//! the file share's per-user mounts never show it.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Read as _};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sha2::{Digest as _, Sha256};

/// The cache folder under the root.
pub const CACHE_DIR: &str = ".mp3-cache";
/// Longest a tick spends making copies.
pub const CONVERT_BUDGET: Duration = Duration::from_secs(120);
/// No copy is made while the root's filesystem has less free than this.
pub const FREE_FLOOR: u64 = 10 * 1024 * 1024 * 1024;
/// One ffmpeg run is killed after this long.
const FFMPEG_LIMIT: Duration = Duration::from_secs(600);
/// Prefix of copies in flight.
const TEMP_PREFIX: &str = ".dn-tmp-";

/// How a copy is made from a library file into a target path: [`ffmpeg`],
/// or a stand-in in tests.
pub type ConvertFn = fn(&Path, &Path) -> io::Result<()>;

/// Whether `source` needs a copy: every file not named `.mp3`.
pub fn needs_copy(source: &Path) -> bool {
    !source
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp3"))
}

/// The copy's file name for a library file at a size and mtime.
pub fn cache_name(source: &Path, revision: (i64, i64)) -> String {
    let mut hash = Sha256::new();
    hash.update(source.as_os_str().as_bytes());
    hash.update(revision.0.to_le_bytes());
    hash.update(revision.1.to_le_bytes());
    let digest = hash.finalize();
    let hex: String = digest[..12]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{hex}.mp3")
}

/// What one [`Cache::fill`] did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Filled {
    /// Copies made.
    pub made: u64,
    /// Copies that failed (logged, not retried until a restart).
    pub failed: u64,
    /// Copies still to make.
    pub left: u64,
    /// Whether copying stopped for want of disk space.
    pub low_space: bool,
}

/// The copies on disk.
pub struct Cache {
    dir: PathBuf,
    ready: HashSet<String>,
}

impl Cache {
    /// The cache under `root`, made if missing, with the copies it holds.
    pub fn open(root: &Path) -> io::Result<Self> {
        let dir = root.join(CACHE_DIR);
        fs::create_dir_all(&dir)?;
        let mut ready = HashSet::new();
        for item in fs::read_dir(&dir)? {
            let name = item?.file_name().to_string_lossy().into_owned();
            if !name.starts_with('.') && name.ends_with(".mp3") {
                ready.insert(name);
            }
        }
        Ok(Self { dir, ready })
    }

    /// The copy named `name`, if it is made.
    pub fn path(&self, name: &str) -> Option<PathBuf> {
        self.ready.contains(name).then(|| self.dir.join(name))
    }

    /// Make the copies in `todo` (name and library file) in order until
    /// `budget` runs out or `going` turns false, skipping those made
    /// already and those in `failed`; a new failure joins `failed`.
    pub fn fill(
        &mut self,
        todo: &[(String, PathBuf)],
        convert: ConvertFn,
        budget: Duration,
        failed: &mut HashSet<String>,
        going: &dyn Fn() -> bool,
    ) -> Filled {
        let started = Instant::now();
        let mut out = Filled::default();
        let pending: Vec<&(String, PathBuf)> = todo
            .iter()
            .filter(|(name, _)| !self.ready.contains(name) && !failed.contains(name))
            .collect();
        for (at, (name, source)) in pending.iter().enumerate() {
            let low = crate::disk::free_bytes(&self.dir).is_ok_and(|free| free < FREE_FLOOR);
            if low || started.elapsed() >= budget || !going() {
                out.low_space = low;
                out.left = (pending.len() - at) as u64;
                break;
            }
            let temp = self.dir.join(format!("{TEMP_PREFIX}{name}"));
            let _ = fs::remove_file(&temp);
            match convert(source, &temp).and_then(|()| fs::rename(&temp, self.dir.join(name))) {
                Ok(()) => {
                    self.ready.insert(name.clone());
                    out.made += 1;
                }
                Err(error) => {
                    let _ = fs::remove_file(&temp);
                    tracing::warn!(%error, file = %source.display(), "playlist folders: MP3 copy failed; skipped until a restart");
                    failed.insert(name.clone());
                    out.failed += 1;
                }
            }
        }
        out
    }

    /// Remove every copy not in `keep`, and leftovers in flight. Returns
    /// how many files went.
    pub fn sweep(&mut self, keep: &HashSet<String>) -> u64 {
        let Ok(items) = fs::read_dir(&self.dir) else {
            return 0;
        };
        let mut removed = 0;
        for item in items.flatten() {
            let name = item.file_name().to_string_lossy().into_owned();
            let stale = name.starts_with(TEMP_PREFIX)
                || (!name.starts_with('.') && name.ends_with(".mp3") && !keep.contains(&name));
            if stale && fs::remove_file(item.path()).is_ok() {
                self.ready.remove(&name);
                removed += 1;
            }
        }
        removed
    }
}

/// Convert `source` to MP3 at `target` with the image's ffmpeg
/// (`DROPPEDNEEDLE_FFMPEG`, else `ffmpeg` on the path): tags and the front
/// cover kept. When the cover cannot be carried (a format the slim ffmpeg
/// cannot size), the song is converted without it rather than not at all.
pub fn ffmpeg(source: &Path, target: &Path) -> io::Result<()> {
    run_ffmpeg(source, target, true).or_else(|with_cover| {
        run_ffmpeg(source, target, false).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("{error}; with the cover: {with_cover}"),
            )
        })
    })
}

fn run_ffmpeg(source: &Path, target: &Path, cover: bool) -> io::Result<()> {
    // Fork: a test or deployment override for the ffmpeg path.
    #[allow(clippy::disallowed_methods)]
    let ffmpeg = std::env::var_os("DROPPEDNEEDLE_FFMPEG")
        .map_or_else(|| PathBuf::from("ffmpeg"), PathBuf::from);
    let nice = Path::new("/usr/bin/nice");
    let mut command = if nice.exists() {
        let mut command = Command::new(nice);
        command.args(["-n", "10"]).arg(&ffmpeg);
        command
    } else {
        Command::new(&ffmpeg)
    };
    // Ogg (Opus, Vorbis) keeps its tags on the audio stream, the rest on
    // the file; ID3 takes the file's.
    let ogg = source
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["opus", "ogg", "oga"]
                .iter()
                .any(|o| ext.eq_ignore_ascii_case(o))
        });
    command
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(source)
        .args(["-map", "0:a:0"]);
    if cover {
        command.args([
            "-map",
            "0:v:0?",
            "-c:v",
            "copy",
            "-disposition:v:0",
            "attached_pic",
        ]);
    }
    command
        .args(["-map_metadata", if ogg { "0:s:a:0" } else { "0" }])
        .args(["-c:a", "libmp3lame", "-b:a", "320k", "-ar", "44100"])
        .args(["-id3v2_version", "3", "-write_id3v1", "1", "-f", "mp3"])
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    // Read stderr aside so a chatty failure cannot fill the pipe and stall.
    let reader = child.stderr.take().map(|mut stderr| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            text
        })
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() > FFMPEG_LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "ffmpeg ran past ten minutes",
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let stderr = reader
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    if !status.success() {
        let tail: String = stderr
            .trim()
            .chars()
            .rev()
            .take(400)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        return Err(io::Error::other(format!("ffmpeg {status}: {tail}")));
    }
    if fs::metadata(target).map(|meta| meta.len()).unwrap_or(0) == 0 {
        return Err(io::Error::other("ffmpeg wrote nothing"));
    }
    Ok(())
}
