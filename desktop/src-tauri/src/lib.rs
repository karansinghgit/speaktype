mod audio;
mod commands;
mod device;
mod dictation;
mod engine;
mod history;
mod legacy;
mod media;
mod models;
mod paste;
mod pill;
mod pipeline;
mod platform;
mod settings;
mod text;
mod tray;

use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, RwLock, TryLockError};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager, WindowEvent};

use crate::{
    device::DeviceInfo,
    dictation::{Controller, DictationState, Event},
    engine::Engine,
    history::History,
    models::{ModelInfo, ModelStore},
    settings::{Settings, SettingsStore},
};

/// Benchmarks for development (`cargo run --release --example transcribe_wav`).
#[doc(hidden)]
pub mod devtools {
    use std::{path::Path, time::Instant};

    /// Downloads a catalog model into `models_dir`, printing progress.
    pub fn download(
        model_id: &str,
        models_dir: &Path,
        accelerator: Option<bool>,
    ) -> Result<(), String> {
        let store = crate::models::ModelStore::new(models_dir.to_path_buf());
        tauri::async_runtime::block_on(store.download(model_id, accelerator, |p| {
            if p.total > 0 {
                println!(
                    "  {}: {:.0}%",
                    p.id,
                    p.downloaded as f64 / p.total as f64 * 100.0
                );
            }
        }))?;
        let status = store
            .statuses()
            .into_iter()
            .find(|s| s.info.id == model_id)
            .ok_or("Unknown model id")?;
        println!(
            "downloaded={} accelerator={:?}",
            status.downloaded, status.accelerator
        );
        Ok(())
    }

    /// Loads a catalog model from `models_dir` and transcribes a WAV file
    /// `runs` times, printing load and transcription times.
    pub fn benchmark(
        model_id: &str,
        models_dir: &Path,
        wav: &Path,
        runs: usize,
    ) -> Result<(), String> {
        let model = crate::models::find(model_id).ok_or("Unknown model id")?;
        let store = crate::models::ModelStore::new(models_dir.to_path_buf());
        let (samples, duration) = crate::media::decode_file(wav)?;

        crate::engine::silence_logs();
        let mut engine = crate::engine::Engine::default();
        let started = Instant::now();
        engine.load(model, &store.path(model))?;
        println!("{model_id}: loaded in {:.2?}", started.elapsed());

        for run in 1..=runs {
            let started = Instant::now();
            let text = engine.transcribe(&samples, "auto")?;
            let elapsed = started.elapsed();
            println!(
                "  run {run}: {duration:.1}s of audio in {elapsed:.2?} ({:.0}x real time)",
                duration / elapsed.as_secs_f64()
            );
            if run == runs {
                println!("  text: {}", text.trim());
            }
        }
        Ok(())
    }
}

/// Locking that ignores poisoning. The data behind these locks stays usable
/// after a panic interrupted an update, and one failed dictation shouldn't make
/// every later command panic too.
pub(crate) trait LockExt<T> {
    fn lock_unpoisoned(&self) -> MutexGuard<'_, T>;
    /// `None` only when another thread holds the lock.
    fn try_lock_unpoisoned(&self) -> Option<MutexGuard<'_, T>>;
}

impl<T> LockExt<T> for Mutex<T> {
    fn lock_unpoisoned(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn try_lock_unpoisoned(&self) -> Option<MutexGuard<'_, T>> {
        match self.try_lock() {
            Ok(guard) => Some(guard),
            Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }
}

/// Bounded timeout for loading a model so a wedged CoreML/ONNX initializer can't
/// hang the pill and engine forever.
const MODEL_LOAD_TIMEOUT: Duration = Duration::from_secs(120);

type SharedOutcome = Arc<(Mutex<Option<Result<(), String>>>, Condvar)>;

#[derive(Default)]
struct LoadCoordinator {
    state: Mutex<LoadState>,
}

#[derive(Default)]
struct LoadState {
    generation: u64,
    in_flight: Option<InFlightLoad>,
}

struct InFlightLoad {
    generation: u64,
    model_id: &'static str,
    started_at: Instant,
    done: SharedOutcome,
}

impl LoadCoordinator {
    fn loading_model(&self) -> Option<&'static str> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .in_flight
            .as_ref()
            .map(|active| active.model_id)
    }

    /// Coordinates loading `model` using `load_fn` with a `timeout`, without
    /// holding `engine` locked while the loader runs.
    fn run_load(
        &self,
        engine: &Mutex<Engine>,
        model: &'static ModelInfo,
        timeout: Duration,
        on_change: impl Fn() + Copy,
        load_fn: impl FnOnce() -> Result<Engine, String> + Send + 'static,
    ) -> Result<(), String> {
        if engine.lock_unpoisoned().loaded_model() == Some(model.id) {
            return Ok(());
        }

        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(active) = &state.in_flight
            && active.model_id == model.id
        {
            let target_gen = active.generation;
            let started_at = active.started_at;
            let done = active.done.clone();
            drop(state);
            return self.wait_for_in_flight(
                target_gen, model.name, started_at, timeout, &done, on_change,
            );
        }

        // Unload any previously active model first so two large models aren't in RAM
        // together, then release `engine` immediately before running the loader.
        engine.lock_unpoisoned().unload();
        state.generation += 1;
        let load_gen = state.generation;
        let done: SharedOutcome = Arc::new((Mutex::new(None), Condvar::new()));
        state.in_flight = Some(InFlightLoad {
            generation: load_gen,
            model_id: model.id,
            started_at: Instant::now(),
            done: done.clone(),
        });
        drop(state);

        on_change();

        let (tx, rx) = std::sync::mpsc::channel();
        let spawn = std::thread::Builder::new()
            .name(format!("model-load-{}", model.id))
            .spawn(move || {
                let _ = tx.send(load_fn());
            });
        if let Err(e) = spawn {
            let err = format!("Couldn't start model loader: {e}");
            self.finish_in_flight(load_gen, &done, Err(err.clone()), on_change);
            return Err(err);
        }

        match rx.recv_timeout(timeout) {
            Ok(Ok(loaded_engine)) => {
                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                if state.generation == load_gen {
                    *engine.lock_unpoisoned() = loaded_engine;
                    if state
                        .in_flight
                        .as_ref()
                        .is_some_and(|active| active.generation == load_gen)
                    {
                        state.in_flight = None;
                    }
                    drop(state);
                    Self::notify_done(&done, Ok(()));
                    on_change();
                    Ok(())
                } else {
                    drop(state);
                    drop(loaded_engine);
                    let err = Err("Model load was superseded".into());
                    Self::notify_done(&done, err.clone());
                    err
                }
            }
            Ok(Err(e)) => {
                self.finish_in_flight(load_gen, &done, Err(e.clone()), on_change);
                Err(e)
            }
            Err(_) => {
                let err = timeout_error(model.name);
                self.finish_in_flight(load_gen, &done, Err(err.clone()), on_change);
                Err(err)
            }
        }
    }

    fn wait_for_in_flight(
        &self,
        target_gen: u64,
        model_name: &str,
        started_at: Instant,
        timeout: Duration,
        done: &SharedOutcome,
        on_change: impl Fn(),
    ) -> Result<(), String> {
        let mut guard = done.0.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(outcome) = guard.as_ref() {
                return outcome.clone();
            }
            let remaining = timeout.saturating_sub(started_at.elapsed());
            if remaining.is_zero() {
                drop(guard);
                let err = timeout_error(model_name);
                self.finish_in_flight(target_gen, done, Err(err.clone()), on_change);
                return Err(err);
            }
            let (next, wait_res) = done
                .1
                .wait_timeout(guard, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            guard = next;
            if let Some(outcome) = guard.as_ref() {
                return outcome.clone();
            }
            if wait_res.timed_out() {
                drop(guard);
                let err = timeout_error(model_name);
                self.finish_in_flight(target_gen, done, Err(err.clone()), on_change);
                return Err(err);
            }
        }
    }

    fn finish_in_flight(
        &self,
        load_gen: u64,
        done: &SharedOutcome,
        outcome: Result<(), String>,
        on_change: impl Fn(),
    ) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let cleared = state
            .in_flight
            .as_ref()
            .is_some_and(|active| active.generation == load_gen);
        if state.generation == load_gen {
            state.generation += 1;
        }
        if cleared {
            state.in_flight = None;
        }
        drop(state);
        Self::notify_done(done, outcome);
        if cleared {
            on_change();
        }
    }

    fn notify_done(done: &SharedOutcome, outcome: Result<(), String>) {
        let mut guard = done.0.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.is_none() {
            *guard = Some(outcome);
            done.1.notify_all();
        }
    }

    fn cancel_in_flight(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.generation += 1;
        let cleared = state.in_flight.take();
        drop(state);
        if let Some(active) = cleared {
            Self::notify_done(&active.done, Err("Model load was cancelled".into()));
            true
        } else {
            false
        }
    }
}

fn timeout_error(model_name: &str) -> String {
    format!("Loading {model_name} timed out — try a smaller model or restart SpeakType")
}

pub(crate) struct AppState {
    settings: RwLock<Settings>,
    settings_store: SettingsStore,
    pub models: ModelStore,
    /// Held while swapping or transcribing, never while initializing weights.
    pub engine: Mutex<Engine>,
    load_coordinator: LoadCoordinator,
    pub history: Mutex<History>,
    pub controller: Controller,
    pub dictation_state: Mutex<DictationState>,
    /// Set when the saved hotkey couldn't be registered at launch.
    pub hotkey_error: Mutex<Option<String>>,
    device: OnceLock<DeviceInfo>,
    /// What was brought over from SpeakType 1 at first launch, until the UI has shown it.
    pub legacy_import: Mutex<Option<legacy::ImportSummary>>,
}

impl AppState {
    pub fn settings(&self) -> Settings {
        self.settings
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn replace_settings(&self, settings: Settings) -> Result<(), String> {
        self.settings_store.save(&settings)?;
        *self
            .settings
            .write()
            .unwrap_or_else(PoisonError::into_inner) = settings;
        Ok(())
    }

    /// Detected once; reading the CPU and memory takes a moment.
    pub fn device(&self) -> &DeviceInfo {
        self.device.get_or_init(device::detect)
    }

    /// The model currently being loaded, if any.
    pub fn loading_model(&self) -> Option<&'static str> {
        self.load_coordinator.loading_model()
    }

    /// Loads `model` into `engine` with a timeout, telling the UI while it happens.
    pub fn ensure_model_loaded(
        &self,
        app: &AppHandle,
        model: &'static ModelInfo,
    ) -> Result<(), String> {
        let path = self.models.path(model);
        self.load_coordinator.run_load(
            &self.engine,
            model,
            MODEL_LOAD_TIMEOUT,
            || {
                let _ = app.emit("engine-changed", ());
            },
            move || Engine::load_standalone(model, &path),
        )
    }

    /// Cancels any pending model-load installation (used when deleting a model).
    pub fn invalidate_model_load(&self, app: &AppHandle) {
        if self.load_coordinator.cancel_in_flight() {
            let _ = app.emit("engine-changed", ());
        }
    }

    /// Loads a downloaded model in the background so the first dictation is fast.
    pub fn warm_up(&self, app: &AppHandle, id: &str) {
        let Some(model) = models::find(id) else {
            return;
        };
        if !self.models.is_downloaded(id) {
            return;
        }
        let app = app.clone();
        let spawned = std::thread::Builder::new()
            .name("warm-up".into())
            .spawn(move || {
                let state = app.state::<AppState>();
                if let Err(e) = state.ensure_model_loaded(&app, model) {
                    eprintln!("[models] warm-up failed: {e}");
                }
            });
        if let Err(e) = spawned {
            eprintln!("[models] couldn't start warm-up: {e}");
        }
    }
}

/// Brings over what SpeakType 1 saved on this computer, once.
///
/// Settings only come across on a fresh install: someone who already set
/// SpeakType 2 up keeps their own. Either way this is recorded in settings, so
/// it never runs twice. Failures are logged and the app starts without the old data.
fn import_speaktype1(
    app: &AppHandle,
    store: &SettingsStore,
    settings: &mut Settings,
    history: &mut History,
    fresh_install: bool,
) -> Option<legacy::ImportSummary> {
    if settings.has_imported_v1 {
        return None;
    }
    let path = legacy::preferences_path(&app.path().home_dir().ok()?)?;
    let data = match legacy::V1Data::read(&path) {
        Ok(data) => data?,
        Err(e) => {
            eprintln!("[legacy] {e}");
            return None;
        }
    };
    let summary = match legacy::import_all(&data, settings, history, fresh_install) {
        Ok(summary) => summary,
        Err(e) => {
            eprintln!("[legacy] couldn't import history: {e}");
            return None;
        }
    };
    settings.has_imported_v1 = true;
    if let Err(e) = store.save(settings) {
        eprintln!("[legacy] couldn't save imported settings: {e}");
    }
    (!summary.is_empty()).then_some(summary)
}

pub fn run() {
    let app = tauri::Builder::default()
        // Launching SpeakType again brings the running app forward instead of
        // starting a second copy with its own tray icon and hotkey.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            tray::open_main_window(app, None);
        }))
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            engine::silence_logs();
            for dir in [app.path().app_config_dir()?, app.path().app_data_dir()?] {
                match legacy::move_early_build_folder(&dir) {
                    Ok(true) => eprintln!(
                        "[legacy] moved data from an early build to {}",
                        dir.display()
                    ),
                    Ok(false) => {}
                    Err(e) => eprintln!("[legacy] couldn't move an early build's data: {e}"),
                }
            }
            let settings_store = SettingsStore::new(app.path().app_config_dir()?);
            let fresh_install = !settings_store.exists();
            let mut settings = settings_store.load();
            let data_dir = app.path().app_data_dir()?;
            let mut history = History::load(&data_dir);
            let legacy_import = import_speaktype1(
                app.handle(),
                &settings_store,
                &mut settings,
                &mut history,
                fresh_install,
            );
            let show_tray_icon = settings.show_tray_icon;

            app.manage(AppState {
                settings: RwLock::new(settings),
                settings_store,
                models: ModelStore::new(data_dir.join("models")),
                engine: Mutex::default(),
                load_coordinator: LoadCoordinator::default(),
                history: Mutex::new(history),
                legacy_import: Mutex::new(legacy_import),
                controller: Controller::spawn(app.handle().clone())?,
                dictation_state: Mutex::new(DictationState::Idle),
                hotkey_error: Mutex::new(None),
                device: OnceLock::new(),
            });

            if let Some(main) = app.get_webview_window("main") {
                platform::style_main_window(&main);
            }

            // Shortcut registration waits on the main thread, so it can't run
            // here before the event loop starts.
            let handle = app.handle().clone();
            std::thread::Builder::new()
                .name("startup".into())
                .spawn(move || {
                    let state = handle.state::<AppState>();
                    // Read now rather than captured above, in case the UI has
                    // already saved a change.
                    let settings = state.settings();
                    let result = state
                        .controller
                        .register_hotkey(&handle, &settings.hotkey, None);
                    if let Err(e) = result {
                        eprintln!("[hotkey] {e}");
                        *state.hotkey_error.lock_unpoisoned() = Some(e);
                    }
                    state.controller.send(Event::RefreshPill);
                    state.warm_up(&handle, &settings.selected_model);
                    state.device();
                })?;

            tray::build(app.handle(), show_tray_icon)?;
            Ok(())
        })
        .on_window_event(|window, event| match (window.label(), event) {
            // Closing the main window keeps SpeakType running in the tray.
            ("main", WindowEvent::CloseRequested { api, .. }) => {
                api.prevent_close();
                let _ = window.hide();
            }
            // The menu bar panel behaves like a popover: it closes when you click elsewhere.
            (tray::PANEL_LABEL, WindowEvent::Focused(false)) => {
                tray::panel_blurred(window.app_handle())
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_status,
            commands::get_settings,
            commands::save_settings,
            commands::list_input_devices,
            commands::list_models,
            commands::get_engine_status,
            commands::get_device_info,
            commands::download_model,
            commands::cancel_download,
            commands::delete_model,
            commands::get_history,
            commands::get_stats,
            commands::delete_history_item,
            commands::clear_history,
            commands::read_history_audio,
            commands::reveal_history_audio,
            commands::get_legacy_status,
            commands::import_legacy,
            commands::toggle_dictation,
            commands::get_dictation_state,
            commands::get_permissions,
            commands::request_permission,
            commands::open_permission_settings,
            commands::check_for_update,
            commands::open_main_window,
            commands::hide_tray_panel,
            commands::quit_app,
        ])
        .build(tauri::generate_context!())
        .expect("error while building SpeakType");

    app.run(|app, event| {
        // macOS: clicking the Dock icon brings the hidden window back.
        #[cfg(target_os = "macos")]
        if let tauri::RunEvent::Reopen { .. } = event {
            tray::open_main_window(app, None);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (app, event);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        thread,
    };

    fn test_model(id: &str) -> &'static ModelInfo {
        models::find(id).expect("catalog model exists")
    }

    #[test]
    fn wedged_load_times_out_and_leaves_engine_unlocked() {
        let coord = LoadCoordinator::default();
        let engine = Mutex::new(Engine::default());
        let changes = AtomicUsize::new(0);
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

        let err = coord
            .run_load(
                &engine,
                test_model("tiny"),
                Duration::from_millis(40),
                || {
                    changes.fetch_add(1, Ordering::SeqCst);
                },
                move || {
                    let _ = release_rx.recv();
                    Ok(Engine::default())
                },
            )
            .unwrap_err();

        assert!(err.contains("timed out"), "{err}");
        assert_eq!(coord.loading_model(), None);
        assert!(engine.try_lock_unpoisoned().is_some());
        assert!(changes.load(Ordering::SeqCst) >= 2);

        // Even when the wedged loader eventually finishes, it must not install or pollute state.
        let _ = release_tx.send(());
        thread::sleep(Duration::from_millis(20));
        assert_eq!(coord.loading_model(), None);
        assert_eq!(engine.lock_unpoisoned().loaded_model(), None);
    }

    #[test]
    fn concurrent_waiter_receives_same_failure_without_double_spawning() {
        let coord = Arc::new(LoadCoordinator::default());
        let engine = Arc::new(Mutex::new(Engine::default()));
        let starts = Arc::new(AtomicUsize::new(0));
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();

        let c1 = coord.clone();
        let e1 = engine.clone();
        let s1 = starts.clone();
        let t1 = thread::spawn(move || {
            c1.run_load(
                &e1,
                test_model("base"),
                Duration::from_secs(2),
                || {},
                move || {
                    s1.fetch_add(1, Ordering::SeqCst);
                    let _ = gate_rx.recv();
                    Err("bad weights".into())
                },
            )
        });

        // Wait briefly until in_flight is visible.
        while coord.loading_model() != Some("base") {
            thread::sleep(Duration::from_millis(5));
        }

        let c2 = coord.clone();
        let e2 = engine.clone();
        let t2 = thread::spawn(move || {
            c2.run_load(
                &e2,
                test_model("base"),
                Duration::from_secs(2),
                || {},
                || panic!("waiter must not spawn a second load"),
            )
        });

        thread::sleep(Duration::from_millis(20));
        let _ = gate_tx.send(());
        let err1 = t1.join().unwrap().unwrap_err();
        let err2 = t2.join().unwrap().unwrap_err();
        assert_eq!(err1, "bad weights");
        assert_eq!(err2, "bad weights");
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert_eq!(coord.loading_model(), None);
    }

    #[test]
    fn cancel_in_flight_prevents_stale_engine_installation() {
        let coord = Arc::new(LoadCoordinator::default());
        let engine = Arc::new(Mutex::new(Engine::default()));
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();

        let c1 = coord.clone();
        let e1 = engine.clone();
        let t1 = thread::spawn(move || {
            c1.run_load(
                &e1,
                test_model("tiny"),
                Duration::from_secs(2),
                || {},
                move || {
                    let _ = gate_rx.recv();
                    Ok(Engine::default())
                },
            )
        });

        while coord.loading_model() != Some("tiny") {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(coord.cancel_in_flight());
        assert_eq!(coord.loading_model(), None);

        let _ = gate_tx.send(());
        let err = t1.join().unwrap().unwrap_err();
        assert_eq!(err, "Model load was superseded");
        assert_eq!(engine.lock_unpoisoned().loaded_model(), None);
    }
}
