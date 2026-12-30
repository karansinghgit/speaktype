//! Speech model catalog and downloads.
//!
//! - Whisper: GGML files that whisper.cpp publishes on Hugging Face. On macOS
//!   each also gets a CoreML encoder so it can run on the Neural Engine.
//! - Parakeet: int8 ONNX exports of NVIDIA's Parakeet TDT, one folder of files.
//! - TinyASR: gzipped files from Telegram's Hugging Face repo, unpacked into one folder.

use std::{
    collections::HashMap,
    fs::File,
    io::{BufReader, Seek},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use flate2::read::GzDecoder;
use futures_util::StreamExt;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::{LockExt, platform};

const WHISPER_BASE_URL: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main";

/// Files in a Parakeet model folder, as `ParakeetModel::load` expects them.
const PARAKEET_FILES: &[&str] = &[
    "nemo128.onnx",
    "vocab.txt",
    "decoder_joint-model.int8.onnx",
    "encoder-model.int8.onnx",
];

/// Pinned, so the files always match the runtime version and the checksums below.
const TINYASR_REVISION: &str = "0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239";

pub const TINYASR_MODEL_FILE: &str = "en-ru-uk.tzf";
pub const TINYASR_VAD_FILE: &str = "silero_vad.onnx";

/// Files in the TinyASR model folder, with the SHA-256 of their gzipped downloads.
const TINYASR_FILES: &[(&str, &str)] = &[
    (
        TINYASR_MODEL_FILE,
        "5215d4e6c90b9c119f1267862d83833ba5b6ea9c28c5df4ebefe4265e26f2f53",
    ),
    (
        TINYASR_VAD_FILE,
        "4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13",
    ),
];

/// Languages Parakeet TDT v3 transcribes.
const PARAKEET_V3_LANGUAGES: &[&str] = &[
    "bg", "cs", "da", "de", "el", "en", "es", "et", "fi", "fr", "hr", "hu", "it", "lt", "lv", "mt",
    "nl", "pl", "pt", "ro", "ru", "sk", "sl", "sv", "uk",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum EngineKind {
    Whisper,
    Parakeet,
    TinyAsr,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub engine: EngineKind,
    /// Whisper: the GGML file name. Parakeet and TinyASR: the folder name.
    #[serde(skip)]
    pub file: &'static str,
    /// Hugging Face repo for Parakeet and TinyASR files.
    #[serde(skip)]
    pub repo: &'static str,
    /// CoreML encoder for the Neural Engine, as published next to the GGML file.
    #[serde(skip)]
    pub coreml_encoder: Option<&'static str>,
    /// Download size of the model itself, without the Neural Engine companion.
    pub size_mb: u32,
    /// Extra download for Neural Engine acceleration, where available.
    pub accelerator_mb: u32,
    pub english_only: bool,
    /// Languages the model can transcribe, or `None` for every Whisper language.
    pub languages: Option<&'static [&'static str]>,
    /// The model can't detect the language: one of `languages` has to be chosen.
    pub requires_language: bool,
    pub description: &'static str,
    /// Relative scores out of 10, shown as bars in AI Models.
    pub speed: f64,
    pub accuracy: f64,
    pub min_ram_gb: u32,
}

/// Neural Engine files up to this size download with the model. Larger ones
/// (1.1 GB for Turbo) are an optional extra the user adds from AI Models.
const AUTO_ACCELERATOR_MB: u32 = 200;

impl ModelInfo {
    pub fn supports_language(&self, language: &str) -> bool {
        if language == "auto" {
            return !self.requires_language;
        }
        self.languages
            .is_none_or(|languages| languages.contains(&language))
    }

    /// Whether dictation can run with this language setting. For most models the
    /// setting is only a hint, so anything goes.
    pub fn accepts_language_setting(&self, language: &str) -> bool {
        !self.requires_language || self.supports_language(language)
    }
}

const WHISPER: ModelInfo = ModelInfo {
    id: "",
    name: "",
    engine: EngineKind::Whisper,
    file: "",
    repo: "",
    coreml_encoder: None,
    size_mb: 0,
    accelerator_mb: 0,
    english_only: false,
    languages: None,
    requires_language: false,
    description: "",
    speed: 0.0,
    accuracy: 0.0,
    min_ram_gb: 0,
};

pub const CATALOG: &[ModelInfo] = &[
    ModelInfo {
        id: "parakeet-tdt-v3",
        name: "Parakeet v3",
        engine: EngineKind::Parakeet,
        file: "parakeet-tdt-0.6b-v3-int8",
        repo: "istupakov/parakeet-tdt-0.6b-v3-onnx",
        size_mb: 640,
        languages: Some(PARAKEET_V3_LANGUAGES),
        description: "Fastest model, with punctuation. English and 24 European languages.",
        speed: 9.7,
        accuracy: 9.2,
        min_ram_gb: 4,
        ..WHISPER
    },
    ModelInfo {
        id: "parakeet-tdt-v2",
        name: "Parakeet v2 (English)",
        engine: EngineKind::Parakeet,
        file: "parakeet-tdt-0.6b-v2-int8",
        repo: "istupakov/parakeet-tdt-0.6b-v2-onnx",
        size_mb: 631,
        english_only: true,
        languages: Some(&["en"]),
        description: "Very fast and accurate for English.",
        speed: 9.8,
        accuracy: 9.1,
        min_ram_gb: 4,
        ..WHISPER
    },
    ModelInfo {
        id: "large-v3-turbo-q5",
        name: "Whisper Large v3 Turbo (compressed)",
        file: "ggml-large-v3-turbo-q5_0.bin",
        coreml_encoder: Some("ggml-large-v3-turbo-encoder.mlmodelc.zip"),
        size_mb: 547,
        accelerator_mb: 1119,
        description: "Near-flagship accuracy at a third of the size. Great for dictation in any language.",
        speed: 7.5,
        accuracy: 9.4,
        min_ram_gb: 6,
        ..WHISPER
    },
    ModelInfo {
        id: "large-v3-turbo",
        name: "Whisper Large v3 Turbo",
        file: "ggml-large-v3-turbo.bin",
        coreml_encoder: Some("ggml-large-v3-turbo-encoder.mlmodelc.zip"),
        size_mb: 1624,
        accelerator_mb: 1119,
        description: "The most accurate Whisper model. Best on machines with a fast GPU.",
        speed: 7.0,
        accuracy: 9.5,
        min_ram_gb: 8,
        ..WHISPER
    },
    ModelInfo {
        id: "small-en",
        name: "Whisper Small (English)",
        file: "ggml-small.en.bin",
        coreml_encoder: Some("ggml-small.en-encoder.mlmodelc.zip"),
        size_mb: 466,
        accelerator_mb: 155,
        english_only: true,
        languages: Some(&["en"]),
        description: "Good balance of speed and accuracy for English.",
        speed: 8.0,
        accuracy: 8.5,
        min_ram_gb: 4,
        ..WHISPER
    },
    ModelInfo {
        id: "base-en",
        name: "Whisper Base (English)",
        file: "ggml-base.en.bin",
        coreml_encoder: Some("ggml-base.en-encoder.mlmodelc.zip"),
        size_mb: 142,
        accelerator_mb: 36,
        english_only: true,
        languages: Some(&["en"]),
        description: "Fast on any machine. Fine for short English dictation.",
        speed: 9.0,
        accuracy: 7.5,
        min_ram_gb: 2,
        ..WHISPER
    },
    ModelInfo {
        id: "base",
        name: "Whisper Base",
        file: "ggml-base.bin",
        coreml_encoder: Some("ggml-base-encoder.mlmodelc.zip"),
        size_mb: 142,
        accelerator_mb: 36,
        description: "Small and quick to download. A good way to get started in any language.",
        speed: 9.0,
        accuracy: 7.3,
        min_ram_gb: 2,
        ..WHISPER
    },
    ModelInfo {
        id: "tiny",
        name: "Whisper Tiny",
        file: "ggml-tiny.bin",
        coreml_encoder: Some("ggml-tiny-encoder.mlmodelc.zip"),
        size_mb: 75,
        accelerator_mb: 14,
        description: "Fastest Whisper model and least accurate. Useful for testing.",
        speed: 9.5,
        accuracy: 6.0,
        min_ram_gb: 2,
        ..WHISPER
    },
    ModelInfo {
        id: "tinyasr-en-ru-uk",
        name: "TinyASR (English, Russian, Ukrainian)",
        engine: EngineKind::TinyAsr,
        file: "tinyasr-en-ru-uk",
        repo: "TelegramMessenger/TinyASR",
        size_mb: 34,
        languages: Some(&["en", "ru", "uk"]),
        requires_language: true,
        description: "Smallest download, with punctuation. You choose which language you speak.",
        // Estimates based on upstream's published benchmarks, not measured in SpeakType.
        speed: 9.6,
        accuracy: 8.5,
        min_ram_gb: 2,
        ..WHISPER
    },
];

/// Whether this build includes Parakeet. Intel Macs don't (see build.rs).
pub const PARAKEET: bool = cfg!(parakeet);

impl ModelInfo {
    /// Whether this build can run the model.
    pub fn is_available(&self) -> bool {
        self.engine != EngineKind::Parakeet || PARAKEET
    }
}

/// The models this build can run, in catalog order.
pub fn available() -> impl Iterator<Item = &'static ModelInfo> {
    CATALOG.iter().filter(|m| m.is_available())
}

/// A model this build can run, by id.
pub fn find(id: &str) -> Option<&'static ModelInfo> {
    available().find(|m| m.id == id)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelStatus {
    #[serde(flatten)]
    pub info: ModelInfo,
    /// Ready to transcribe.
    pub downloaded: bool,
    pub downloading: bool,
    /// Whether Neural Engine acceleration applies on this computer, and is installed.
    pub accelerator: Accelerator,
    /// What a fresh download fetches on this computer, including any Neural Engine files.
    pub download_mb: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Accelerator {
    /// Not offered for this model on this OS.
    None,
    Missing,
    Installed,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadProgress {
    pub id: String,
    pub downloaded: u64,
    pub total: u64,
}

/// One file to fetch for a model.
struct Asset {
    url: String,
    /// Where the finished file (or, for zips, the extracted folder) ends up.
    dest: PathBuf,
    packing: Packing,
}

/// How an asset is packed for download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Packing {
    None,
    /// A folder, extracted next to `dest`. The zip is removed.
    Zip,
    /// A single file, checked against the SHA-256 of the gzip before unpacking.
    Gzip {
        sha256: &'static str,
    },
}

impl Packing {
    fn part_suffix(self) -> &'static str {
        match self {
            Packing::None => ".part",
            Packing::Zip => ".zip.part",
            Packing::Gzip { .. } => ".gz.part",
        }
    }
}

/// Gives up on a connection that stops sending data, instead of showing the
/// download as in progress forever.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How often download progress is reported.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

pub struct ModelStore {
    dir: PathBuf,
    /// Downloads in progress, by model id, with their cancel flags.
    active: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

impl ModelStore {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            active: Mutex::new(HashMap::new()),
        }
    }

    /// Nothing panics while holding this lock and the map is valid after every
    /// operation, so a poisoned lock is still safe to use.
    fn active(&self) -> MutexGuard<'_, HashMap<String, Arc<AtomicBool>>> {
        self.active.lock_unpoisoned()
    }

    /// The Whisper file, or the Parakeet or TinyASR folder, the engine loads.
    pub fn path(&self, model: &ModelInfo) -> PathBuf {
        self.dir.join(model.file)
    }

    fn coreml_path(&self, model: &ModelInfo) -> Option<PathBuf> {
        let zip = model.coreml_encoder.filter(|_| platform::NEURAL_ENGINE)?;
        Some(self.dir.join(zip.trim_end_matches(".zip")))
    }

    /// Files for a model on this OS. The Neural Engine companion is included when
    /// `with_accelerator` is true.
    fn assets(&self, model: &ModelInfo, with_accelerator: bool) -> Vec<Asset> {
        match model.engine {
            EngineKind::Whisper => {
                let mut assets = vec![Asset {
                    url: format!("{WHISPER_BASE_URL}/{}", model.file),
                    dest: self.path(model),
                    packing: Packing::None,
                }];
                if let (true, Some(zip), Some(dest)) = (
                    with_accelerator,
                    model.coreml_encoder,
                    self.coreml_path(model),
                ) {
                    assets.push(Asset {
                        url: format!("{WHISPER_BASE_URL}/{zip}"),
                        dest,
                        packing: Packing::Zip,
                    });
                }
                assets
            }
            EngineKind::Parakeet => PARAKEET_FILES
                .iter()
                .map(|file| Asset {
                    url: format!("https://huggingface.co/{}/resolve/main/{file}", model.repo),
                    dest: self.path(model).join(file),
                    packing: Packing::None,
                })
                .collect(),
            EngineKind::TinyAsr => TINYASR_FILES
                .iter()
                .map(|&(file, sha256)| Asset {
                    url: format!(
                        "https://huggingface.co/{}/resolve/{TINYASR_REVISION}/models/{file}.gz",
                        model.repo
                    ),
                    dest: self.path(model).join(file),
                    packing: Packing::Gzip { sha256 },
                })
                .collect(),
        }
    }

    /// Ready to transcribe. Files only appear under their final names once
    /// complete, so presence means the download finished.
    pub fn is_downloaded(&self, id: &str) -> bool {
        find(id).is_some_and(|m| self.is_ready(m))
    }

    fn is_ready(&self, model: &ModelInfo) -> bool {
        match model.engine {
            EngineKind::Whisper => self.path(model).is_file(),
            EngineKind::Parakeet => {
                let dir = self.path(model);
                PARAKEET_FILES.iter().all(|f| dir.join(f).is_file())
            }
            EngineKind::TinyAsr => {
                let dir = self.path(model);
                TINYASR_FILES.iter().all(|(f, _)| dir.join(f).is_file())
            }
        }
    }

    fn accelerator(&self, model: &ModelInfo) -> Accelerator {
        match self.coreml_path(model) {
            None => Accelerator::None,
            Some(path) if path.is_dir() => Accelerator::Installed,
            Some(_) => Accelerator::Missing,
        }
    }

    pub fn statuses(&self) -> Vec<ModelStatus> {
        let active = self.active();
        available()
            .map(|m| ModelStatus {
                info: *m,
                downloaded: self.is_ready(m),
                downloading: active.contains_key(m.id),
                accelerator: self.accelerator(m),
                download_mb: m.size_mb
                    + if auto_accelerator(m) {
                        m.accelerator_mb
                    } else {
                        0
                    },
            })
            .collect()
    }

    /// Asks a running download to stop. It ends with a "Download cancelled" error.
    pub fn cancel(&self, id: &str) {
        if let Some(flag) = self.active().get(id) {
            flag.store(true, Ordering::Relaxed);
        }
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        let model = find(id).ok_or("Unknown model")?;
        let mut paths = vec![self.path(model)];
        // Large Turbo and its compressed build share one encoder; keep it while either is installed.
        if let Some(coreml) = self.coreml_path(model) {
            let shared = CATALOG.iter().any(|other| {
                other.id != model.id
                    && other.coreml_encoder == model.coreml_encoder
                    && self.is_ready(other)
            });
            if !shared {
                paths.push(coreml);
            }
        }
        for path in paths {
            let result = if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            if let Err(e) = result
                && e.kind() != std::io::ErrorKind::NotFound
            {
                return Err(e.to_string());
            }
        }
        Ok(())
    }

    /// Downloads whatever the model is still missing, reporting combined progress
    /// a few times a second. `accelerator` asks for the Neural Engine files; by
    /// default they're included only when small. Also adds them to an
    /// already-installed Whisper model.
    pub async fn download(
        &self,
        id: &str,
        accelerator: Option<bool>,
        on_progress: impl Fn(DownloadProgress),
    ) -> Result<(), String> {
        let model = find(id).ok_or("Unknown model")?;
        let cancelled = Arc::new(AtomicBool::new(false));
        {
            let mut active = self.active();
            if active.contains_key(id) {
                return Err("This model is already downloading".into());
            }
            active.insert(id.to_string(), cancelled.clone());
        }
        // Clears the entry however this ends, including if the future is dropped.
        let _active = ActiveDownload { store: self, id };

        let with_accelerator = accelerator.unwrap_or_else(|| auto_accelerator(model));
        self.fetch_missing(model, with_accelerator, &cancelled, &on_progress)
            .await
    }

    async fn fetch_missing(
        &self,
        model: &ModelInfo,
        with_accelerator: bool,
        cancelled: &AtomicBool,
        on_progress: &impl Fn(DownloadProgress),
    ) -> Result<(), String> {
        let missing: Vec<Asset> = self
            .assets(model, with_accelerator)
            .into_iter()
            .filter(|asset| !asset.dest.exists())
            .collect();
        if missing.is_empty() {
            return Ok(());
        }

        let client = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .build()
            .map_err(|e| format!("Download failed: {e}"))?;
        let mut sizes = Vec::with_capacity(missing.len());
        for asset in &missing {
            let size = client
                .head(&asset.url)
                .send()
                .await
                .and_then(|r| r.error_for_status())
                .map_err(|e| format!("Download failed: {e}"))?
                .content_length()
                .unwrap_or(0);
            sizes.push(size);
        }
        let total: u64 = sizes.iter().sum();

        let mut done = 0;
        let report = |downloaded: u64| {
            on_progress(DownloadProgress {
                id: model.id.into(),
                downloaded,
                total,
            })
        };
        let download = Download {
            client: &client,
            model_id: model.id,
            cancelled,
        };
        for (asset, size) in missing.iter().zip(sizes) {
            download
                .fetch(asset, size, &|bytes| report(done + bytes))
                .await?;
            done += size;
        }
        report(total);
        Ok(())
    }
}

/// Removes a model from `ModelStore::active` when dropped.
struct ActiveDownload<'a> {
    store: &'a ModelStore,
    id: &'a str,
}

impl Drop for ActiveDownload<'_> {
    fn drop(&mut self) {
        self.store.active().remove(self.id);
    }
}

/// What every asset of one model's download shares.
struct Download<'a> {
    client: &'a reqwest::Client,
    /// Names the temporary files, so models sharing an asset (the Turbo encoder)
    /// can download at the same time without writing to the same file.
    model_id: &'a str,
    cancelled: &'a AtomicBool,
}

impl Download<'_> {
    async fn fetch(
        &self,
        asset: &Asset,
        expected: u64,
        on_bytes: &impl Fn(u64),
    ) -> Result<(), String> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err("Download cancelled".into());
        }
        let dir = asset.dest.parent().ok_or("Invalid model path")?;
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|e| e.to_string())?;
        let part = with_suffix(
            &asset.dest,
            &format!(".{}{}", self.model_id, asset.packing.part_suffix()),
        );

        if let Err(e) = self.fetch_to(&asset.url, &part, expected, on_bytes).await {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(e);
        }

        // Packed files are extracted to a temporary place, then moved, so a half-extracted
        // model never looks installed. Unpacking takes a while, so it runs off the async
        // runtime.
        let staging = with_suffix(&asset.dest, &format!(".{}.extracting", self.model_id));
        let (archive, dest) = (part.clone(), asset.dest.clone());
        let result = match asset.packing {
            Packing::None => tokio::fs::rename(&part, &asset.dest)
                .await
                .map_err(|e| e.to_string()),
            Packing::Zip => tauri::async_runtime::spawn_blocking(move || {
                let result = install_zip(&archive, &staging, &dest);
                let _ = std::fs::remove_dir_all(&staging);
                result
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()))
            .map_err(|e| format!("Couldn't unpack the Neural Engine files: {e}")),
            Packing::Gzip { sha256 } => tauri::async_runtime::spawn_blocking(move || {
                let result = install_gzip(&archive, &staging, &dest, sha256);
                let _ = std::fs::remove_file(&staging);
                result
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()))
            .map_err(|e| format!("Couldn't unpack the model: {e}")),
        };
        let _ = tokio::fs::remove_file(&part).await;
        result
    }

    /// Streams `url` into `part`, flushed to disk, checking for cancellation as
    /// chunks arrive.
    async fn fetch_to(
        &self,
        url: &str,
        part: &Path,
        expected: u64,
        on_bytes: &impl Fn(u64),
    ) -> Result<(), String> {
        let response = self
            .client
            .get(url)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| format!("Download failed: {e}"))?;
        let mut file = tokio::fs::File::create(part)
            .await
            .map_err(|e| e.to_string())?;
        let mut stream = response.bytes_stream();
        let mut downloaded = 0u64;
        let mut last_report = Instant::now();

        while let Some(chunk) = stream.next().await {
            if self.cancelled.load(Ordering::Relaxed) {
                return Err("Download cancelled".into());
            }
            let chunk = chunk.map_err(|e| format!("Download interrupted: {e}"))?;
            file.write_all(&chunk).await.map_err(|e| e.to_string())?;
            downloaded += chunk.len() as u64;
            if last_report.elapsed() >= PROGRESS_INTERVAL {
                on_bytes(downloaded);
                last_report = Instant::now();
            }
        }
        if expected > 0 && downloaded != expected {
            return Err(format!(
                "Download incomplete: got {downloaded} of {expected} bytes"
            ));
        }
        // Flushed to disk before it's renamed into place, so a power loss can't
        // leave a truncated model under its final name. `flush` reports any
        // failed buffered write, which `sync_all` alone would not.
        file.flush().await.map_err(|e| e.to_string())?;
        file.sync_all().await.map_err(|e| e.to_string())
    }
}

/// Unzips `zip` into `staging` and moves the folder named like `dest` into place.
fn install_zip(zip: &Path, staging: &Path, dest: &Path) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(staging);
    platform::extract_zip(zip, staging)?;
    let name = dest.file_name().ok_or("Invalid model path")?;
    match std::fs::rename(staging.join(name), dest) {
        Ok(()) => Ok(()),
        // Another model sharing these files finished first.
        Err(_) if dest.is_dir() => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Checks `archive` against `sha256`, unpacks it into `staging` and moves that into place.
fn install_gzip(archive: &Path, staging: &Path, dest: &Path, sha256: &str) -> Result<(), String> {
    let mut packed = File::open(archive).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut packed, &mut hasher).map_err(|e| e.to_string())?;
    if format!("{:x}", hasher.finalize()) != sha256 {
        return Err("the downloaded file is damaged. Try again".into());
    }

    packed.rewind().map_err(|e| e.to_string())?;
    let mut unpacked = File::create(staging).map_err(|e| e.to_string())?;
    std::io::copy(&mut GzDecoder::new(BufReader::new(packed)), &mut unpacked)
        .map_err(|e| e.to_string())?;
    // On disk before it's renamed, so a power loss can't leave a truncated model.
    unpacked.sync_all().map_err(|e| e.to_string())?;
    drop(unpacked);
    std::fs::rename(staging, dest).map_err(|e| e.to_string())
}

/// Whether a model's Neural Engine files download with it by default on this OS.
fn auto_accelerator(model: &ModelInfo) -> bool {
    platform::NEURAL_ENGINE
        && model.coreml_encoder.is_some()
        && model.accelerator_mb <= AUTO_ACCELERATOR_MB
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_ids_are_unique() {
        let mut ids: Vec<_> = CATALOG.iter().map(|m| m.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), CATALOG.len());
    }

    #[test]
    fn language_support() {
        let v3 = find("parakeet-tdt-v3").unwrap();
        assert!(v3.supports_language("auto"));
        assert!(v3.supports_language("de"));
        assert!(!v3.supports_language("hi"));
        assert!(find("large-v3-turbo").unwrap().supports_language("hi"));
        assert!(!find("small-en").unwrap().supports_language("fr"));
    }

    #[test]
    fn tinyasr_needs_one_of_its_languages() {
        let tiny = find("tinyasr-en-ru-uk").unwrap();
        for language in ["en", "ru", "uk"] {
            assert!(tiny.accepts_language_setting(language), "{language}");
        }
        for language in ["auto", "de", ""] {
            assert!(!tiny.accepts_language_setting(language), "{language}");
        }
        // Elsewhere the setting is a hint, so nothing is refused.
        assert!(
            find("parakeet-tdt-v3")
                .unwrap()
                .accepts_language_setting("hi")
        );
        assert!(find("base").unwrap().accepts_language_setting("auto"));
        // A model that needs a language has to say which ones it has.
        assert!(
            CATALOG
                .iter()
                .all(|m| !m.requires_language || m.languages.is_some())
        );
    }

    #[test]
    fn tinyasr_assets_are_pinned_and_unpacked_into_one_folder() {
        let store = ModelStore::new(PathBuf::from("/models"));
        let assets = store.assets(find("tinyasr-en-ru-uk").unwrap(), true);
        assert_eq!(assets.len(), TINYASR_FILES.len());
        assert_eq!(
            assets[0].url,
            format!(
                "https://huggingface.co/TelegramMessenger/TinyASR/resolve/{TINYASR_REVISION}/models/en-ru-uk.tzf.gz"
            )
        );
        assert_eq!(
            assets[0].dest,
            PathBuf::from("/models/tinyasr-en-ru-uk/en-ru-uk.tzf")
        );
        assert!(
            assets
                .iter()
                .all(|a| matches!(a.packing, Packing::Gzip { sha256 } if sha256.len() == 64))
        );
    }

    #[test]
    fn parakeet_assets_live_in_one_folder() {
        let store = ModelStore::new(PathBuf::from("/models"));
        let assets = store.assets(find("parakeet-tdt-v2").unwrap(), true);
        assert_eq!(assets.len(), PARAKEET_FILES.len());
        assert!(
            assets
                .iter()
                .all(|a| a.dest.starts_with("/models/parakeet-tdt-0.6b-v2-int8"))
        );
        assert!(
            assets[0]
                .url
                .starts_with("https://huggingface.co/istupakov/parakeet-tdt-0.6b-v2-onnx/")
        );
    }

    /// A fresh models directory under the system temp dir, removed on drop.
    struct TempStore {
        store: ModelStore,
        root: PathBuf,
    }

    impl TempStore {
        fn new() -> Self {
            let root =
                std::env::temp_dir().join(format!("speaktype-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&root).unwrap();
            Self {
                store: ModelStore::new(root.clone()),
                root,
            }
        }

        fn touch(&self, model: &ModelInfo) {
            let path = self.store.path(model);
            match model.engine {
                EngineKind::Whisper => std::fs::write(path, b"ggml").unwrap(),
                EngineKind::Parakeet => {
                    std::fs::create_dir_all(&path).unwrap();
                    for file in PARAKEET_FILES {
                        std::fs::write(path.join(file), b"onnx").unwrap();
                    }
                }
                EngineKind::TinyAsr => {
                    std::fs::create_dir_all(&path).unwrap();
                    for (file, _) in TINYASR_FILES {
                        std::fs::write(path.join(file), b"tzf").unwrap();
                    }
                }
            }
        }
    }

    impl Drop for TempStore {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn whisper_assets_add_the_encoder_only_when_asked_and_supported() {
        let store = ModelStore::new(PathBuf::from("/models"));
        let model = find("base").unwrap();

        let plain = store.assets(model, false);
        assert_eq!(plain.len(), 1);
        assert_eq!(plain[0].dest, PathBuf::from("/models/ggml-base.bin"));
        assert_eq!(plain[0].url, format!("{WHISPER_BASE_URL}/ggml-base.bin"));
        assert_eq!(plain[0].packing, Packing::None);

        let accelerated = store.assets(model, true);
        if platform::NEURAL_ENGINE {
            assert_eq!(accelerated.len(), 2);
            let encoder = &accelerated[1];
            assert_eq!(encoder.packing, Packing::Zip);
            assert_eq!(
                encoder.dest,
                PathBuf::from("/models/ggml-base-encoder.mlmodelc")
            );
            assert!(encoder.url.ends_with("/ggml-base-encoder.mlmodelc.zip"));
        } else {
            assert_eq!(accelerated.len(), 1);
        }
    }

    #[test]
    fn statuses_include_small_encoders_in_the_download_size() {
        let store = ModelStore::new(PathBuf::from("/nonexistent/models"));
        let statuses = store.statuses();
        assert_eq!(statuses.len(), available().count());
        let size = |id: &str| {
            statuses
                .iter()
                .find(|s| s.info.id == id)
                .unwrap()
                .download_mb
        };
        let small = if platform::NEURAL_ENGINE {
            142 + 36
        } else {
            142
        };
        assert_eq!(size("base"), small);
        // Turbo's 1.1 GB encoder is an optional extra.
        assert_eq!(size("large-v3-turbo"), 1624);
        assert!(statuses.iter().all(|s| !s.downloaded && !s.downloading));
    }

    #[test]
    fn parakeet_is_ready_only_with_every_file() {
        let temp = TempStore::new();
        let model = find("parakeet-tdt-v3").unwrap();
        assert!(!temp.store.is_downloaded(model.id));
        temp.touch(model);
        assert!(temp.store.is_downloaded(model.id));
        std::fs::remove_file(temp.store.path(model).join(PARAKEET_FILES[1])).unwrap();
        assert!(!temp.store.is_downloaded(model.id));
        assert!(!temp.store.is_downloaded("no-such-model"));
    }

    #[test]
    fn tinyasr_is_ready_only_with_every_file_and_deletes_cleanly() {
        let temp = TempStore::new();
        let model = find("tinyasr-en-ru-uk").unwrap();
        temp.touch(model);
        assert!(temp.store.is_downloaded(model.id));
        std::fs::remove_file(temp.store.path(model).join(TINYASR_VAD_FILE)).unwrap();
        assert!(!temp.store.is_downloaded(model.id));
        temp.store.delete(model.id).unwrap();
        assert!(!temp.store.path(model).exists());
    }

    #[test]
    fn gzip_files_are_checked_before_they_are_installed() {
        let temp = TempStore::new();
        let (archive, staging, dest) = (
            temp.root.join("model.gz"),
            temp.root.join("model.extracting"),
            temp.root.join("model"),
        );
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut encoder, b"weights").unwrap();
        let packed = encoder.finish().unwrap();
        std::fs::write(&archive, &packed).unwrap();

        assert!(install_gzip(&archive, &staging, &dest, &"0".repeat(64)).is_err());
        assert!(!dest.exists());

        let sha256 = format!("{:x}", Sha256::digest(&packed));
        install_gzip(&archive, &staging, &dest, &sha256).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"weights");
        assert!(!staging.exists());
    }

    #[test]
    fn delete_keeps_an_encoder_another_model_still_uses() {
        let temp = TempStore::new();
        let turbo = find("large-v3-turbo").unwrap();
        let compressed = find("large-v3-turbo-q5").unwrap();
        temp.touch(turbo);
        temp.touch(compressed);
        let encoder = temp.store.coreml_path(turbo);
        if let Some(encoder) = &encoder {
            std::fs::create_dir_all(encoder).unwrap();
            assert_eq!(temp.store.accelerator(turbo), Accelerator::Installed);
        }

        temp.store.delete(turbo.id).unwrap();
        assert!(!temp.store.is_downloaded(turbo.id));
        if let Some(encoder) = &encoder {
            assert!(encoder.is_dir(), "still used by the compressed model");
        }

        temp.store.delete(compressed.id).unwrap();
        if let Some(encoder) = &encoder {
            assert!(!encoder.exists());
        }
        // Deleting something that isn't installed is fine; unknown ids aren't.
        temp.store.delete(compressed.id).unwrap();
        assert!(temp.store.delete("no-such-model").is_err());
    }

    #[test]
    fn download_of_an_installed_model_needs_no_network_and_clears_its_entry() {
        let temp = TempStore::new();
        let model = find("tiny").unwrap();
        temp.touch(model);

        let result = tauri::async_runtime::block_on(temp.store.download(
            model.id,
            Some(false),
            |_| panic!("nothing to report"),
        ));
        assert_eq!(result, Ok(()));
        assert!(temp.store.active().is_empty());

        let unknown =
            tauri::async_runtime::block_on(temp.store.download("no-such-model", None, |_| {}));
        assert!(unknown.is_err());
    }

    #[test]
    fn a_second_download_of_the_same_model_is_refused() {
        let temp = TempStore::new();
        let flag = Arc::new(AtomicBool::new(false));
        temp.store.active().insert("tiny".into(), flag.clone());

        let result = tauri::async_runtime::block_on(temp.store.download("tiny", None, |_| {}));
        assert_eq!(result, Err("This model is already downloading".into()));
        // The refused attempt must not clear the running download's entry.
        assert!(temp.store.active().contains_key("tiny"));

        temp.store.cancel("tiny");
        assert!(flag.load(Ordering::Relaxed));
    }

    #[test]
    fn active_entry_is_removed_when_a_download_is_dropped() {
        let store = ModelStore::new(PathBuf::from("/models"));
        store
            .active()
            .insert("tiny".into(), Arc::new(AtomicBool::new(false)));
        drop(ActiveDownload {
            store: &store,
            id: "tiny",
        });
        assert!(store.active().is_empty());
    }

    #[test]
    fn temporary_names_extend_the_file_name() {
        assert_eq!(
            with_suffix(Path::new("/m/ggml-base.bin"), ".base.part"),
            PathBuf::from("/m/ggml-base.bin.base.part")
        );
        assert_eq!(
            with_suffix(Path::new("/m/enc.mlmodelc"), ".tiny.extracting"),
            PathBuf::from("/m/enc.mlmodelc.tiny.extracting")
        );
    }
}
