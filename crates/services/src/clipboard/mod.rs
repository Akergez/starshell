mod images;
pub mod paste;
pub mod snippets;

pub use paste::{PasteShortcut, auto_paste_after_close, send_paste_shortcut, shortcut_for_app};
pub use snippets::Snippet;

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use tokio::time::Duration;

const THUMB_MAX_WIDTH: u32 = 640;
const THUMB_MAX_HEIGHT: u32 = 280;
const WARMUP_THUMB_LIMIT: usize = 40;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardItem {
    pub id: String,
    pub preview: String,
    pub is_image: bool,
    pub image_path: Option<PathBuf>,
}

pub enum ClipboardContent {
    Text(String),
    Image(Vec<u8>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DbStamp {
    pub modified: Option<SystemTime>,
    pub size: u64,
}

#[derive(Default)]
struct HistoryCache {
    populated: bool,
    db_stamp: Option<DbStamp>,
    items: Vec<ClipboardItem>,
}

fn thumb_cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("starshell")
        .join("clipboard-thumbs")
}

fn cliphist_db_path() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from("~/.cache"))
        .join("cliphist")
        .join("db")
}

pub fn cliphist_db_stamp() -> Option<DbStamp> {
    let meta = std::fs::metadata(cliphist_db_path()).ok()?;
    Some(DbStamp {
        modified: meta.modified().ok(),
        size: meta.len(),
    })
}

fn thumb_path_for_id(id: &str) -> PathBuf {
    thumb_cache_dir().join(format!("{id}-thumb.png"))
}

fn write_file_atomic(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = target.with_extension(format!("png.tmp.{}.{seq}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    if let Err(err) = std::fs::rename(&tmp, target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

fn encode_thumbnail_png(bytes: &[u8]) -> Option<Vec<u8>> {
    let image = image::load_from_memory(bytes).ok()?;
    let thumb = if image.width() > THUMB_MAX_WIDTH || image.height() > THUMB_MAX_HEIGHT {
        image.thumbnail(THUMB_MAX_WIDTH, THUMB_MAX_HEIGHT)
    } else {
        image
    };
    let rgba = thumb.to_rgba8();
    let mut out = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new_with_quality(
        &mut out,
        image::codecs::png::CompressionType::Fast,
        image::codecs::png::FilterType::Adaptive,
    );
    image::ImageEncoder::write_image(
        encoder,
        rgba.as_raw(),
        rgba.width(),
        rgba.height(),
        image::ExtendedColorType::Rgba8,
    )
    .ok()?;
    Some(out)
}

fn decode_content(bytes: Vec<u8>, is_image: bool) -> Result<ClipboardContent, String> {
    if bytes.is_empty() {
        return Err("clipboard.copy_error".into());
    }
    if is_image {
        let format = image::guess_format(&bytes).map_err(|_| "clipboard.copy_error".to_string())?;
        if format == image::ImageFormat::Png {
            // Fast header-only dimension validation: avoids full multi-megapixel
            // decompression just to return the exact original PNG bytes.
            let reader = image::ImageReader::with_format(
                std::io::Cursor::new(&bytes),
                image::ImageFormat::Png,
            );
            reader
                .into_dimensions()
                .map_err(|_| "clipboard.copy_error".to_string())?;
            return Ok(ClipboardContent::Image(bytes));
        }
        let image =
            image::load_from_memory(&bytes).map_err(|_| "clipboard.copy_error".to_string())?;
        let mut png = std::io::Cursor::new(Vec::new());
        image
            .write_to(&mut png, image::ImageFormat::Png)
            .map_err(|_| "clipboard.copy_error".to_string())?;
        Ok(ClipboardContent::Image(png.into_inner()))
    } else {
        String::from_utf8(bytes)
            .map(ClipboardContent::Text)
            .map_err(|_| "clipboard.copy_error".to_string())
    }
}

fn has_history_watcher(processes: &str, mime: &str) -> bool {
    processes.lines().any(|line| {
        let arguments: Vec<_> = line.split_whitespace().collect();
        let requested = arguments
            .windows(2)
            .find_map(|pair| matches!(pair[0], "--type" | "-t").then_some(pair[1]))
            .or_else(|| {
                arguments
                    .iter()
                    .find_map(|argument| argument.strip_prefix("--type="))
            });
        requested.is_none_or(|requested| requested.split('/').next() == Some(mime))
            && (arguments.contains(&"--watch") || arguments.contains(&"-w"))
            && arguments.contains(&"cliphist")
            && arguments.contains(&"store")
    })
}

fn local_image_path(text: &str) -> Option<PathBuf> {
    let text = text.trim();
    if text.lines().count() != 1 {
        return None;
    }
    let path = if text.starts_with("file://") {
        reqwest::Url::parse(text).ok()?.to_file_path().ok()?
    } else {
        PathBuf::from(text)
    };
    if !path.is_absolute() {
        return None;
    }
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    matches!(
        extension.as_str(),
        "png" | "jpeg" | "jpg" | "webp" | "gif" | "bmp" | "tiff" | "tif"
    )
    .then_some(path)
}

fn cache_local_image(id: &str, text: &str) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};
    let bytes = std::fs::read(local_image_path(text)?).ok()?;
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hash);
    let cache_dir = thumb_cache_dir();
    let _ = std::fs::create_dir_all(&cache_dir);
    let path = cache_dir.join(format!("{id}-{:x}-thumb.png", hash.finish()));
    if !path.is_file() {
        let thumb = encode_thumbnail_png(&bytes)?;
        write_file_atomic(&path, &thumb).ok()?;
    }
    Some(path)
}

fn parse_image_preview(raw: &str) -> String {
    let inner = raw
        .strip_prefix("[[ binary data")
        .unwrap_or(raw)
        .trim_end_matches(']')
        .trim();

    let tokens: Vec<&str> = inner.split_whitespace().collect();
    let mut size_part = String::new();
    let mut format_part = String::new();
    let mut dimensions_part = String::new();

    let mut index = 0;
    while index < tokens.len() {
        let token = tokens[index];
        if (token.chars().all(|c| c.is_ascii_digit() || c == '.')
            || token.chars().any(|c| c.is_ascii_digit()))
            && index + 1 < tokens.len()
        {
            let next = tokens[index + 1];
            if next.ends_with('B') || next == "bytes" {
                size_part = format!("{token} {next}");
                index += 2;
                continue;
            }
        }
        if token.contains('x')
            && token.chars().all(|c| c.is_ascii_digit() || c == 'x')
            && !token.starts_with('x')
            && !token.ends_with('x')
        {
            dimensions_part = token.replace('x', "×");
            index += 1;
            continue;
        }
        if matches!(
            token.to_lowercase().as_str(),
            "png" | "jpeg" | "jpg" | "webp" | "gif" | "bmp" | "svg"
        ) {
            format_part = token.to_uppercase();
            index += 1;
            continue;
        }
        index += 1;
    }

    let mut parts = Vec::new();
    if !format_part.is_empty() {
        parts.push(format_part);
    }
    if !dimensions_part.is_empty() {
        parts.push(dimensions_part);
    }
    if !size_part.is_empty() {
        parts.push(size_part);
    }

    if parts.is_empty() {
        if !inner.is_empty() {
            inner.to_string()
        } else {
            String::new()
        }
    } else {
        parts.join(" • ")
    }
}

#[derive(Clone)]
pub struct ClipboardService {
    fallback_history: Arc<Mutex<VecDeque<String>>>,
    snippets: Arc<Mutex<snippets::SnippetsConfig>>,
    images: Arc<Mutex<images::HistoryImages>>,
    cache: Arc<Mutex<HistoryCache>>,
}

impl Default for ClipboardService {
    fn default() -> Self {
        Self::new()
    }
}

impl ClipboardService {
    pub fn new() -> Self {
        let service = Self {
            fallback_history: Arc::new(Mutex::new(VecDeque::new())),
            snippets: Arc::new(Mutex::new(snippets::SnippetsConfig::load())),
            images: Arc::new(Mutex::new(images::HistoryImages::default())),
            cache: Arc::new(Mutex::new(HistoryCache::default())),
        };

        let has_cliphist = Command::new("cliphist")
            .arg("version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

        if has_cliphist {
            service.ensure_watch_daemon();
            service.spawn_warmup();
        } else {
            let svc = service.clone();
            crate::spawn_tokio(async move {
                svc.start_watcher().await;
            });
        }

        service
    }

    fn ensure_watch_daemon(&self) {
        crate::spawn_tokio(async {
            let output = tokio::process::Command::new("pgrep")
                .args(["-a", "-x", "wl-paste"])
                .output()
                .await;
            let processes = output
                .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
                .unwrap_or_default();
            for mime in ["text", "image"] {
                if !has_history_watcher(&processes, mime) {
                    let _ = tokio::process::Command::new("wl-paste")
                        .args(["--type", mime, "--watch", "cliphist", "store"])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn();
                }
            }
        });
    }

    /// Pre-loads clipboard history and generates missing resized thumbnails in
    /// the background after daemon startup so the very first Win+V / Alt+V opens
    /// instantaneously.
    fn spawn_warmup(&self) {
        let service = self.clone();
        crate::spawn_tokio(async move {
            tokio::time::sleep(Duration::from_millis(400)).await;
            let svc = service.clone();
            let items = crate::spawn_blocking(move || {
                // Clean up legacy uncompressed /tmp cache if present.
                let _ = std::fs::remove_dir_all("/tmp/starshell_clipboard");
                svc.fetch_history_fast()
            })
            .await
            .unwrap_or_default();

            let pending: Vec<ClipboardItem> = items
                .iter()
                .filter(|item| item.is_image && item.image_path.is_none())
                .take(WARMUP_THUMB_LIMIT)
                .cloned()
                .collect();

            for item in pending {
                let svc = service.clone();
                let _ = crate::spawn_blocking(move || svc.ensure_thumbnail(&item)).await;
                tokio::task::yield_now().await;
            }

            let valid_ids: HashSet<String> = items.into_iter().map(|item| item.id).collect();
            let _ = crate::spawn_blocking(move || prune_orphan_thumbnails(&valid_ids)).await;
        });
    }

    async fn start_watcher(&self) {
        use tokio::io::AsyncBufReadExt;
        let mut last_text = String::new();
        loop {
            let watcher = tokio::process::Command::new("wl-paste")
                .args(["--type", "text", "--watch", "echo"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn();
            if let Ok(mut watcher) = watcher
                && let Some(stdout) = watcher.stdout.take()
            {
                let mut changes = tokio::io::BufReader::new(stdout).lines();
                while let Ok(Some(_)) = changes.next_line().await {
                    self.record_clipboard_text(&mut last_text).await;
                }
                let _ = watcher.kill().await;
            }
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    }

    async fn record_clipboard_text(&self, last_text: &mut String) {
        let Ok(out) = tokio::process::Command::new("wl-paste")
            .args(["-t", "text"])
            .output()
            .await
        else {
            return;
        };
        if !out.status.success() {
            return;
        }
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if text.is_empty() || text == *last_text {
            return;
        }
        *last_text = text.clone();
        if let Ok(mut guard) = self.fallback_history.lock() {
            guard.retain(|x| x != &text);
            guard.push_front(text);
            if guard.len() > 50 {
                guard.pop_back();
            }
        }
    }

    /// Returns the cached history immediately if `cliphist/db` has not changed
    /// since the last fetch (~0.01 ms). When `cliphist/db` changed (e.g. the
    /// user just copied a new item right before pressing Alt+V), runs the fast
    /// metadata-only `cliphist list` (~12 ms, < 1 frame) so Frame 1 already
    /// shows the newest item at index 0 without any stale flash or selection jump.
    pub fn fresh_or_cached_history(&self) -> (Option<DbStamp>, Vec<ClipboardItem>) {
        let current_stamp = cliphist_db_stamp();
        if let Ok(guard) = self.cache.lock()
            && guard.populated
            && current_stamp.is_some()
            && guard.db_stamp == current_stamp
        {
            return (guard.db_stamp, guard.items.clone());
        }
        let items = self.fetch_history_fast();
        (cliphist_db_stamp(), items)
    }

    /// Returns the most recently cached history snapshot without spawning any
    /// subprocesses or touching disk.
    pub fn cached_history(&self) -> Option<(Option<DbStamp>, Vec<ClipboardItem>)> {
        let guard = self.cache.lock().ok()?;
        guard
            .populated
            .then(|| (guard.db_stamp, guard.items.clone()))
    }

    /// Fast, non-blocking history fetch: reads `cliphist list` metadata and
    /// binds already-cached thumbnails via `is_file()` without ever decoding
    /// images synchronously.
    pub fn fetch_history_fast(&self) -> Vec<ClipboardItem> {
        let stamp = cliphist_db_stamp();
        let output = Command::new("cliphist").arg("list").output();

        if let Ok(out) = output
            && out.status.success()
        {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let mut items = Vec::new();
            let cache_dir = thumb_cache_dir();

            for line in stdout.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }

                if let Some((id, rest)) = line.split_once('\t') {
                    let id_trimmed = id.trim();
                    let rest_trimmed = rest.trim();
                    let is_binary_image = rest_trimmed.starts_with("[[ binary data")
                        || rest_trimmed.contains("[[ binary data");

                    let (is_image, preview, image_path) = if is_binary_image {
                        let clean_preview = parse_image_preview(rest_trimmed);
                        let thumb = cache_dir.join(format!("{id_trimmed}-thumb.png"));
                        let resolved = thumb.is_file().then_some(thumb);
                        (true, clean_preview, resolved)
                    } else if local_image_path(rest_trimmed).is_some() {
                        let cached = find_local_image_thumb(&cache_dir, id_trimmed);
                        (true, rest_trimmed.to_string(), cached)
                    } else {
                        (false, rest_trimmed.to_string(), None)
                    };

                    items.push(ClipboardItem {
                        id: id_trimmed.to_string(),
                        preview,
                        is_image,
                        image_path,
                    });
                }
            }

            if !items.is_empty() {
                if let Ok(mut images) = self.images.lock() {
                    images.retain_unique(&mut items);
                }
                if let Ok(mut cache) = self.cache.lock() {
                    cache.populated = true;
                    cache.db_stamp = stamp;
                    cache.items = items.clone();
                }
                return items;
            }
        }

        if let Ok(guard) = self.fallback_history.lock() {
            let mut items = guard
                .iter()
                .map(|text| {
                    use std::hash::{Hash, Hasher};
                    let mut hash = std::collections::hash_map::DefaultHasher::new();
                    text.hash(&mut hash);
                    let id = format!("fallback-{:x}", hash.finish());
                    let is_local_img = local_image_path(text).is_some();
                    let image_path = is_local_img
                        .then(|| cache_local_image(&id, text))
                        .flatten();
                    ClipboardItem {
                        id,
                        preview: text.clone(),
                        is_image: is_local_img && image_path.is_some(),
                        image_path,
                    }
                })
                .collect();
            if let Ok(mut images) = self.images.lock() {
                images.retain_unique(&mut items);
            }
            if let Ok(mut cache) = self.cache.lock() {
                cache.populated = true;
                cache.db_stamp = stamp;
                cache.items = items.clone();
            }
            return items;
        }

        Vec::new()
    }

    pub fn fetch_history(&self) -> Vec<ClipboardItem> {
        self.fetch_history_fast()
    }

    /// Generates (if missing) a compact resized PNG thumbnail on disk for a
    /// single image clipboard item and updates the in-memory cache.
    pub fn ensure_thumbnail(&self, item: &ClipboardItem) -> Option<PathBuf> {
        if !item.is_image {
            return None;
        }
        if let Some(ref existing) = item.image_path
            && existing.is_file()
        {
            return Some(existing.clone());
        }

        let resolved = if local_image_path(&item.preview).is_some() {
            let full_text = self.get_item_text(item);
            cache_local_image(&item.id, &full_text)
        } else {
            let thumb = thumb_path_for_id(&item.id);
            if thumb.is_file() {
                Some(thumb)
            } else {
                let out = Command::new("cliphist")
                    .args(["decode", &item.id])
                    .output()
                    .ok()?;
                if !out.status.success() || out.stdout.is_empty() {
                    return None;
                }
                let png = encode_thumbnail_png(&out.stdout)?;
                write_file_atomic(&thumb, &png).ok()?;
                Some(thumb)
            }
        }?;

        if let Ok(mut cache) = self.cache.lock() {
            for cached in &mut cache.items {
                if cached.id == item.id {
                    cached.image_path = Some(resolved.clone());
                }
            }
            if let Ok(mut images) = self.images.lock() {
                images.retain_unique(&mut cache.items);
            }
        }

        Some(resolved)
    }

    /// Reads the FULL-RESOLUTION original payload for copying (never the
    /// downscaled preview thumbnail).
    pub fn read_item(&self, item: &ClipboardItem) -> Result<ClipboardContent, String> {
        if item.id.starts_with("fallback-") {
            if item.is_image
                && let Some(path) = local_image_path(&item.preview)
                && let Ok(bytes) = std::fs::read(path)
            {
                return decode_content(bytes, true);
            }
            return Ok(ClipboardContent::Text(item.preview.clone()));
        }
        if !item.is_image
            && self
                .fallback_history
                .lock()
                .is_ok_and(|history| history.iter().any(|text| text == &item.preview))
        {
            return Ok(ClipboardContent::Text(item.preview.clone()));
        }

        let output = Command::new("cliphist")
            .args(["decode", &item.id])
            .output()
            .map_err(|_| "clipboard.copy_error".to_string())?;
        if !output.status.success() {
            return Err("clipboard.copy_error".into());
        }
        if item.is_image
            && let Ok(text) = std::str::from_utf8(&output.stdout)
            && let Some(path) = local_image_path(text)
        {
            let bytes = std::fs::read(path).map_err(|_| "clipboard.copy_error".to_string())?;
            return decode_content(bytes, true);
        }
        decode_content(output.stdout, item.is_image)
    }

    pub fn get_item_text(&self, item: &ClipboardItem) -> String {
        if let Ok(out) = Command::new("cliphist").args(["decode", &item.id]).output()
            && out.status.success()
            && !out.stdout.is_empty()
        {
            return String::from_utf8_lossy(&out.stdout).to_string();
        }
        item.preview.clone()
    }

    pub fn copy_binary(&self, bytes: &[u8], mime: &str) -> bool {
        let Ok(mut child) = Command::new("wl-copy")
            .args(["--type", mime])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return false;
        };
        let written = child.stdin.take().is_some_and(|mut stdin| {
            use std::io::Write;
            stdin.write_all(bytes).is_ok()
        });
        let success = child.wait().is_ok_and(|status| status.success());
        written && success
    }

    pub fn copy_item(&self, item: &ClipboardItem) -> bool {
        match self.read_item(item) {
            Ok(ClipboardContent::Text(text)) => self.copy_text(&text),
            Ok(ClipboardContent::Image(bytes)) => self.copy_binary(&bytes, "image/png"),
            Err(_) => {
                if !item.is_image {
                    self.copy_text(&item.preview)
                } else {
                    false
                }
            }
        }
    }

    pub fn delete_history_item(&self, id: &str) -> bool {
        if id.starts_with("fallback-") {
            if let Ok(mut guard) = self.fallback_history.lock() {
                guard.retain(|text| {
                    use std::hash::{Hash, Hasher};
                    let mut hash = std::collections::hash_map::DefaultHasher::new();
                    text.hash(&mut hash);
                    format!("fallback-{:x}", hash.finish()) != id
                });
            }
            if let Ok(mut cache) = self.cache.lock() {
                cache.items.retain(|item| item.id != id);
            }
            return true;
        }

        let Ok(out) = Command::new("cliphist").arg("list").output() else {
            return false;
        };
        if !out.status.success() {
            return false;
        }
        let Some(target_line) = String::from_utf8_lossy(&out.stdout)
            .lines()
            .find(|line| line.split_once('\t').is_some_and(|(lid, _)| lid.trim() == id))
            .map(str::to_owned)
        else {
            return false;
        };
        let Ok(mut child) = Command::new("cliphist")
            .arg("delete")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return false;
        };
        let written = child.stdin.take().is_some_and(|mut stdin| {
            use std::io::Write;
            writeln!(stdin, "{target_line}").is_ok()
        });
        let success = written && child.wait().is_ok_and(|s| s.success());
        if success {
            let _ = std::fs::remove_file(thumb_path_for_id(id));
            if let Ok(mut cache) = self.cache.lock() {
                cache.items.retain(|item| item.id != id);
                cache.db_stamp = cliphist_db_stamp();
            }
        }
        success
    }

    pub fn clear_history(&self) -> bool {
        if let Ok(mut guard) = self.fallback_history.lock() {
            guard.clear();
        }
        let _ = Command::new("cliphist").arg("wipe").status();
        let _ = Command::new("wl-copy")
            .arg("-c")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = std::fs::remove_dir_all(thumb_cache_dir());
        let _ = std::fs::remove_dir_all("/tmp/starshell_clipboard");
        if let Ok(mut images) = self.images.lock() {
            *images = images::HistoryImages::default();
        }
        if let Ok(mut cache) = self.cache.lock() {
            cache.items.clear();
            cache.db_stamp = cliphist_db_stamp();
        }
        true
    }

    pub fn get_snippets(&self) -> Vec<Snippet> {
        self.snippets
            .lock()
            .map(|guard| guard.snippets.clone())
            .unwrap_or_default()
    }

    pub fn add_snippet(&self, title: &str, content: &str) -> Option<Snippet> {
        let mut guard = self.snippets.lock().ok()?;
        Some(guard.add(title.to_string(), content.to_string()))
    }

    pub fn remove_snippet(&self, id: &str) -> bool {
        let mut guard = match self.snippets.lock() {
            Ok(guard) => guard,
            Err(_) => return false,
        };
        guard.remove(id)
    }

    pub fn pin_from_history(&self, item: &ClipboardItem) -> bool {
        if item.is_image {
            return false;
        }

        let content = item.preview.trim();
        if content.is_empty() {
            return false;
        }

        let first_line = content.lines().next().unwrap_or(content).trim();
        let title = if first_line.chars().count() > 30 {
            let truncated: String = first_line.chars().take(27).collect();
            format!("{truncated}...")
        } else {
            first_line.to_string()
        };

        self.add_snippet(&title, content).is_some()
    }

    pub fn is_pinned(&self, content: &str) -> bool {
        self.snippets
            .lock()
            .map(|guard| {
                guard
                    .snippets
                    .iter()
                    .any(|snippet| snippet.content == content)
            })
            .unwrap_or(false)
    }

    pub fn copy_text(&self, text: &str) -> bool {
        // Without explicit `--type`, `wl-copy` advertises all standard text MIME
        // types (`text/plain`, `text/plain;charset=utf-8`, `UTF8_STRING`,
        // `STRING`, `TEXT`) for maximum Wayland and XWayland compatibility.
        let Ok(mut child) = Command::new("wl-copy")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return false;
        };
        let written = child.stdin.take().is_some_and(|mut stdin| {
            use std::io::Write;
            stdin.write_all(text.as_bytes()).is_ok()
        });
        let success = child.wait().is_ok_and(|status| status.success());
        written && success
    }
}

fn find_local_image_thumb(cache_dir: &Path, id: &str) -> Option<PathBuf> {
    let prefix = format!("{id}-");
    let entries = std::fs::read_dir(cache_dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with(&prefix) && name.ends_with("-thumb.png") {
            let path = entry.path();
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

fn prune_orphan_thumbnails(valid_ids: &HashSet<String>) {
    let cache_dir = thumb_cache_dir();
    let Ok(entries) = std::fs::read_dir(&cache_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.contains(".tmp.") {
            let _ = std::fs::remove_file(entry.path());
            continue;
        }
        if let Some(stem) = name.strip_suffix("-thumb.png") {
            let id = stem.split('-').next().unwrap_or(stem);
            if !valid_ids.contains(id) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_payloads_keep_their_original_encoding_when_copied() {
        let mut source = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 1)
            .write_to(&mut source, image::ImageFormat::Png)
            .expect("PNG fixture");
        let original = source.into_inner();
        let ClipboardContent::Image(copied) =
            decode_content(original.clone(), true).expect("PNG payload")
        else {
            panic!("image payload");
        };
        assert_eq!(copied, original);
    }

    #[test]
    fn general_watchers_cover_images_and_text_without_extra_daemons() {
        for process in [
            "10 wl-paste --watch cliphist store",
            "10 wl-paste -w cliphist store",
        ] {
            assert!(has_history_watcher(process, "image"));
            assert!(has_history_watcher(process, "text"));
        }
        assert!(has_history_watcher(
            "10 wl-paste --type=image/png --watch cliphist store",
            "image"
        ));
        assert!(!has_history_watcher(
            "10 wl-paste --type=image/png --watch cliphist store",
            "text"
        ));
        assert!(!has_history_watcher(
            "10 wl-paste --watch another store",
            "image"
        ));
    }

    #[test]
    fn image_payloads_are_validated_and_normalized_to_png() {
        let mut source = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 1)
            .write_to(&mut source, image::ImageFormat::Jpeg)
            .expect("JPEG fixture");
        let ClipboardContent::Image(bytes) =
            decode_content(source.into_inner(), true).expect("image payload")
        else {
            panic!("image payload");
        };
        assert_eq!(
            image::guess_format(&bytes).expect("image format"),
            image::ImageFormat::Png
        );
        let decoded = image::load_from_memory(&bytes).expect("PNG payload");
        assert_eq!((decoded.width(), decoded.height()), (2, 1));
    }

    #[test]
    fn invalid_clipboard_data_never_becomes_a_copy_payload() {
        assert!(decode_content(Vec::new(), false).is_err());
        assert!(decode_content(vec![0xff], false).is_err());
        assert!(decode_content(b"not an image".to_vec(), true).is_err());
        let ClipboardContent::Text(text) =
            decode_content("primera\nsegunda 🚀".as_bytes().to_vec(), false)
                .expect("UTF-8 payload")
        else {
            panic!("text payload");
        };
        assert_eq!(text, "primera\nsegunda 🚀");
    }

    #[test]
    fn text_watcher_does_not_mask_a_missing_image_watcher() {
        let text = "10 wl-paste --type text --watch cliphist store";
        assert!(has_history_watcher(text, "text"));
        assert!(!has_history_watcher(text, "image"));
        let both = format!("{text}\n11 wl-paste -t image --watch cliphist store");
        assert!(has_history_watcher(&both, "image"));
        assert!(!has_history_watcher(
            "12 wl-paste --type image --watch another store",
            "image"
        ));
    }

    #[test]
    fn local_images_and_file_uris_produce_png_payloads() {
        let directory =
            std::env::temp_dir().join(format!("starshell-image-test-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("fixture directory");
        let source = directory.join("image with spaces.jpg");
        image::DynamicImage::new_rgb8(3, 2)
            .save(&source)
            .expect("JPEG fixture");
        let uri = reqwest::Url::from_file_path(&source).expect("file URI");
        for text in [source.to_string_lossy().into_owned(), uri.to_string()] {
            let path = cache_local_image("local-image-test", &text).expect("cached PNG");
            let bytes = std::fs::read(&path).expect("cached image");
            assert_eq!(
                image::guess_format(&bytes).expect("format"),
                image::ImageFormat::Png
            );
            let decoded = image::load_from_memory(&bytes).expect("PNG");
            assert_eq!((decoded.width(), decoded.height()), (3, 2));
        }
        let first = cache_local_image("local-image-test", uri.as_ref()).expect("first image");
        image::DynamicImage::new_rgb8(4, 2)
            .save(&source)
            .expect("changed fixture");
        let second = cache_local_image("local-image-test", uri.as_ref()).expect("changed image");
        assert_ne!(first, second);
        std::fs::write(&source, "invalid image").expect("invalid fixture");
        assert!(cache_local_image("local-image-test", uri.as_ref()).is_none());
        assert!(local_image_path("https://example.com/image.png").is_none());
        assert!(local_image_path("relative.png").is_none());
        assert!(local_image_path("/one.png\n/two.png").is_none());
        let _ = std::fs::remove_file(first);
        let _ = std::fs::remove_file(second);
        std::fs::remove_dir_all(directory).expect("fixture cleanup");
    }

    #[test]
    fn large_images_are_downscaled_into_compact_thumbnails() {
        let mut source = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2400, 1200)
            .write_to(&mut source, image::ImageFormat::Png)
            .expect("large PNG");
        let thumb_bytes = encode_thumbnail_png(&source.into_inner()).expect("thumbnail");
        let decoded = image::load_from_memory(&thumb_bytes).expect("decoded thumbnail");
        assert!(decoded.width() <= THUMB_MAX_WIDTH);
        assert!(decoded.height() <= THUMB_MAX_HEIGHT);
    }

    #[test]
    fn test_parse_image_preview() {
        assert_eq!(
            parse_image_preview("[[ binary data 37 KiB png 563x773 ]]"),
            "PNG • 563×773 • 37 KiB"
        );
        assert_eq!(
            parse_image_preview("[[ binary data 1.2 MiB jpeg 1920x1080 ]]"),
            "JPEG • 1920×1080 • 1.2 MiB"
        );
        assert_eq!(parse_image_preview("[[ binary data 500 B ]]"), "500 B");
        assert_eq!(parse_image_preview("[[ binary data ]]"), "");
    }

    #[test]
    fn test_fetch_history_with_real_cliphist() {
        let service = ClipboardService {
            fallback_history: Arc::new(Mutex::new(VecDeque::new())),
            snippets: Arc::new(Mutex::new(snippets::SnippetsConfig::default())),
            images: Arc::new(Mutex::new(images::HistoryImages::default())),
            cache: Arc::new(Mutex::new(HistoryCache::default())),
        };
        let started = std::time::Instant::now();
        let items = service.fetch_history();
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "fetch_history should be fast, took {elapsed:?}"
        );
        for item in &items {
            if item.is_image {
                assert!(!item.preview.contains("[[ binary data"));
                if let Some(ref path) = item.image_path {
                    assert!(path.exists());
                }
            }
        }
    }
}
