use crate::CompositorService;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WallpaperEngine {
    #[default]
    Awww,
    Swww,
    Swaybg,
    Missing,
}

fn program_exists(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|directory| directory.join(program).is_file())
    })
}

impl WallpaperEngine {
    pub fn detect() -> Self {
        [Self::Awww, Self::Swww, Self::Swaybg]
            .into_iter()
            .find(|engine| program_exists(engine.cli_cmd()))
            .unwrap_or(Self::Missing)
    }

    pub fn cli_cmd(&self) -> &'static str {
        match self {
            Self::Awww => "awww",
            Self::Swww | Self::Missing => "swww",
            Self::Swaybg => "swaybg",
        }
    }

    pub fn daemon_cmd(&self) -> Option<&'static str> {
        match self {
            Self::Awww => Some("awww-daemon"),
            Self::Swww => Some("swww-daemon"),
            Self::Swaybg | Self::Missing => None,
        }
    }
}

#[derive(Clone)]
pub struct WallpaperService {
    current: Arc<Mutex<Option<PathBuf>>>,
    pub engine: WallpaperEngine,
    compositor: CompositorService,
    config_file: PathBuf,
    changed: tokio::sync::broadcast::Sender<PathBuf>,
    background: Arc<Mutex<Option<std::process::Child>>>,
}

impl WallpaperService {
    pub fn new(compositor: CompositorService) -> Self {
        let config_dir = dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("~/.config"))
            .join("starshell");
        let _ = fs::create_dir_all(&config_dir);
        let config_file = config_dir.join("current_wallpaper");
        let engine = WallpaperEngine::detect();

        let (changed, _) = tokio::sync::broadcast::channel(16);
        let service = Self {
            current: Arc::new(Mutex::new(None)),
            engine,
            compositor,
            config_file,
            changed,
            background: Arc::new(Mutex::new(None)),
        };

        service.ensure_daemon_in_background();
        service.restore_saved_wallpaper();
        service
    }

    pub fn get_current_wallpaper(&self) -> Option<PathBuf> {
        if let Ok(guard) = self.current.lock()
            && let Some(ref path) = *guard
        {
            return Some(path.clone());
        }
        if self.config_file.exists()
            && let Ok(content) = fs::read_to_string(&self.config_file)
        {
            let path = PathBuf::from(content.trim());
            if path.exists() {
                return Some(path);
            }
        }
        None
    }

    pub fn get_blurred_wallpaper(&self) -> Option<PathBuf> {
        let current = self.get_current_wallpaper()?;
        Self::create_or_get_blur(&current)
    }

    pub fn create_or_get_blur(src: &Path) -> Option<PathBuf> {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let metadata = std::fs::metadata(src).ok()?;
        let modified = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let mut hasher = DefaultHasher::new();
        src.hash(&mut hasher);
        modified.hash(&mut hasher);
        let hash = hasher.finish();

        let cache_dir = PathBuf::from("/tmp/starshell_blur");
        let _ = std::fs::create_dir_all(&cache_dir);
        let cached_path = cache_dir.join(format!("{:x}.jpg", hash));

        if cached_path
            .metadata()
            .map(|m| m.is_file() && m.len() > 0)
            .unwrap_or(false)
        {
            return Some(cached_path);
        }

        let img = image::open(src).ok()?;
        let orig_w = img.width();
        let orig_h = img.height();
        if orig_w == 0 || orig_h == 0 {
            return None;
        }

        let target_w = 960.min(orig_w).max(1);
        let target_h = ((target_w as f32 * (orig_h as f32 / orig_w as f32)) as u32).max(1);

        // JPEG does not support an alpha channel, so convert to RGB8 before saving.
        let downscaled = img
            .resize_exact(target_w, target_h, image::imageops::FilterType::Triangle)
            .to_rgb8();
        let blurred = image::imageops::blur(&downscaled, 4.5);

        let tmp_path = cache_dir.join(format!("{:x}.{}.tmp.jpg", hash, std::process::id()));
        if blurred.save(&tmp_path).is_err() || std::fs::rename(&tmp_path, &cached_path).is_err() {
            let _ = std::fs::remove_file(&tmp_path);
            return None;
        }

        Some(cached_path)
    }

    /// Checks if the daemon is active.
    fn is_daemon_running(&self) -> bool {
        Command::new(self.engine.cli_cmd())
            .arg("query")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    pub fn ensure_daemon_in_background(&self) {
        let Some(daemon) = self.engine.daemon_cmd() else {
            return;
        };
        if self.is_daemon_running() {
            return;
        }
        crate::log_info!("Wallpaper", "Starting {daemon}");

        let _ = Command::new(daemon)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();

        for _ in 0..10 {
            std::thread::sleep(std::time::Duration::from_millis(150));
            if self.is_daemon_running() {
                break;
            }
        }
    }

    /// Restores previously saved wallpaper from disk.
    fn restore_saved_wallpaper(&self) {
        if self.config_file.exists()
            && let Ok(content) = fs::read_to_string(&self.config_file)
        {
            let path = PathBuf::from(content.trim());
            if path.exists() {
                self.set_wallpaper_internal(&path, false);
            }
        }
    }

    pub async fn pick_wallpaper_file() -> Option<PathBuf> {
        crate::spawn_blocking(|| {
            let zenity_output = Command::new("zenity")
                .arg("--file-selection")
                .arg("--title=Select Wallpaper")
                .arg("--file-filter=*.png *.jpg *.jpeg *.webp")
                .output();

            if let Ok(out) = zenity_output
                && out.status.success()
            {
                let path_str = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !path_str.is_empty() {
                    return Some(PathBuf::from(path_str));
                }
            }

            let kdialog_output = Command::new("kdialog")
                .args(["--getopenfilename", ".", "*.png *.jpg *.jpeg *.webp"])
                .output();

            if let Ok(out) = kdialog_output
                && out.status.success()
            {
                let path_str = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !path_str.is_empty() {
                    return Some(PathBuf::from(path_str));
                }
            }

            None
        })
        .await
        .unwrap_or(None)
    }

    pub fn set_wallpaper(&self, path: impl AsRef<Path>) -> bool {
        self.set_wallpaper_internal(path.as_ref(), true)
    }

    fn set_wallpaper_internal(&self, path: &Path, save_to_disk: bool) -> bool {
        if !path.exists() {
            crate::log_warn!("Wallpaper", "File does not exist: {}", path.display());
            return false;
        }

        self.ensure_daemon_in_background();

        let path_buf = path.to_path_buf();
        let path_str = path_buf.to_string_lossy().to_string();
        let engine = self.engine;
        let compositor = self.compositor.clone();

        if let Ok(mut current_guard) = self.current.lock() {
            *current_guard = Some(path_buf.clone());
        }

        let _ = self.changed.send(path_buf.clone());

        let blur_target = path.to_path_buf();
        crate::spawn_tokio(async move {
            let _ = crate::spawn_blocking(move || {
                Self::create_or_get_blur(&blur_target);
            })
            .await;
        });

        if save_to_disk {
            let _ = fs::write(&self.config_file, &path_str);
        }

        if engine == WallpaperEngine::Swaybg {
            self.show_with_swaybg(&path_buf);
            return true;
        }
        if engine == WallpaperEngine::Missing {
            crate::log_warn!(
                "Wallpaper",
                "No wallpaper tool found; install awww, swww or swaybg"
            );
            return true;
        }

        crate::spawn_blocking(move || {
            let refresh_rate = compositor.get_refresh_rate();
            let current_fps = if refresh_rate.is_finite() && refresh_rate > 0.0 {
                (refresh_rate.round() as u32).max(30)
            } else {
                60
            };

            let output = Command::new(engine.cli_cmd())
                .args([
                    "img",
                    &path_str,
                    "--transition-type",
                    "outer",
                    "--transition-step",
                    "90",
                    "--transition-fps",
                    &current_fps.to_string(),
                    "--transition-duration",
                    "0.8",
                ])
                .output();

            match output {
                Ok(out) => {
                    if !out.status.success() {
                        let err = String::from_utf8_lossy(&out.stderr);
                        crate::log_warn!("Wallpaper", "{} img error: {}", engine.cli_cmd(), err);
                    } else {
                        crate::log_info!("Wallpaper", "Wallpaper changed to {path_str}");
                    }
                }
                Err(e) => {
                    crate::log_warn!("Wallpaper", "Failed to execute {}: {}", engine.cli_cmd(), e);
                }
            }
        });

        true
    }

    fn show_with_swaybg(&self, path: &Path) {
        use std::os::unix::process::CommandExt;
        let Ok(mut background) = self.background.lock() else {
            return;
        };
        let mut command = Command::new("swaybg");
        command
            .args(["--mode", "fill", "--image"])
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: prctl is async-signal-safe and only ties the child's lifetime to ours.
        unsafe {
            command.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        match command.spawn() {
            Ok(child) => {
                if let Some(mut previous) = background.replace(child) {
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_millis(500));
                        let _ = previous.kill();
                        let _ = previous.wait();
                    });
                }
            }
            Err(error) => crate::log_error!("Wallpaper", "Could not start swaybg: {error}"),
        }
    }

    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<PathBuf> {
        self.changed.subscribe()
    }

    pub fn dominant_color(path: &Path) -> Result<[u8; 3], String> {
        let image = image::open(path)
            .map_err(|error| error.to_string())?
            .thumbnail(128, 128)
            .to_rgba8();
        Self::palette_color(image.pixels().map(|pixel| pixel.0))
            .ok_or_else(|| "Wallpaper has no visible pixels".to_owned())
    }

    fn palette_color(pixels: impl Iterator<Item = [u8; 4]>) -> Option<[u8; 3]> {
        use material_colors::color::Argb;
        use material_colors::quantize::{Quantizer, QuantizerCelebi};
        use material_colors::score::Score;

        let visible: Vec<Argb> = pixels
            .filter(|[_, _, _, alpha]| *alpha >= 128)
            .map(|[r, g, b, alpha]| Argb::new(alpha, r, g, b))
            .collect();
        if visible.is_empty() {
            return None;
        }
        let quantized = QuantizerCelebi::quantize(&visible, 128);
        let fallback = quantized
            .color_to_count
            .iter()
            .max_by_key(|(_, count)| *count)
            .map(|(color, _)| *color);
        let ranked = Score::score(&quantized.color_to_count, Some(1), fallback, Some(true));
        let best = ranked.first().copied().or(fallback)?;
        Some([best.red, best.green, best.blue])
    }

    pub fn get_current(&self) -> Option<PathBuf> {
        self.current.lock().ok().and_then(|guard| guard.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_uses_wallpaper_pixels_and_ignores_transparency() {
        let pixels = [[210, 70, 40, 255], [211, 71, 41, 255], [0, 0, 255, 0]];
        assert_eq!(
            WallpaperService::palette_color(pixels.into_iter()),
            Some([210, 70, 40])
        );
        assert_eq!(
            WallpaperService::palette_color([[0, 0, 0, 0]].into_iter()),
            None
        );
    }

    #[test]
    fn create_or_get_blur_writes_valid_jpeg_and_replaces_empty_cache() {
        let src = std::env::temp_dir().join(format!(
            "starshell_blur_test_{}.png",
            std::process::id()
        ));
        let rgba = image::RgbaImage::from_pixel(32, 24, image::Rgba([40, 80, 160, 200]));
        rgba.save(&src).expect("save test rgba png");

        let first = WallpaperService::create_or_get_blur(&src).expect("blur creation succeeded");
        assert!(first.metadata().expect("stat blur").len() > 0);
        assert!(image::open(&first).is_ok());

        // Simulate a stale 0-byte cache file left by the old RGBA-to-JPEG failure.
        std::fs::write(&first, []).expect("truncate cache");
        let second = WallpaperService::create_or_get_blur(&src).expect("blur regenerated");
        assert_eq!(first, second);
        assert!(second.metadata().expect("stat regenerated blur").len() > 0);
        assert!(image::open(&second).is_ok());

        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&second);
    }
}
