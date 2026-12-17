#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod backend;
mod config_store;
mod messages;
mod tools;
mod ui;
mod wake;

use messages::AppEvent;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

fn main() -> eframe::Result {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,jarvis_desktop=debug".into()),
        )
        .init();
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let config = config_store::load_config();
    let secrets = config_store::load_secrets(&config);

    // Audio meters shared by the audio threads and the HUD; the backend owns the devices.
    let levels = Arc::new(audio::levels::Levels::default());

    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (evt_tx, evt_rx) = std::sync::mpsc::channel::<AppEvent>();

    // The egui context is only known once the window exists; the backend repaints through it.
    let ctx_slot: Arc<Mutex<Option<egui::Context>>> = Arc::new(Mutex::new(None));
    let emit: backend::session::Emit = {
        let ctx_slot = ctx_slot.clone();
        Arc::new(move |e: AppEvent| {
            // Mirror what matters for debugging into the terminal log.
            match &e {
                AppEvent::Status { service, ok, message } => {
                    if *ok {
                        tracing::info!("status {service:?}: {message}");
                    } else {
                        tracing::warn!("status {service:?} FAILED: {message}");
                    }
                }
                AppEvent::Transcript { role: messages::Role::Error, text } => {
                    tracing::error!("{text}")
                }
                AppEvent::GeminiTest(r) => tracing::info!("gemini test: {r:?}"),
                AppEvent::HaTest(Ok((msg, _))) => tracing::info!("ha test: {msg}"),
                AppEvent::HaTest(Err(err)) => tracing::warn!("ha test FAILED: {err}"),
                AppEvent::SettingsSaved(r) => tracing::info!("settings saved: {r:?}"),
                AppEvent::AudioTest(Err(err)) => tracing::warn!("audio test FAILED: {err}"),
                _ => {}
            }
            let _ = evt_tx.send(e);
            if let Some(ctx) = ctx_slot.lock().unwrap().as_ref() {
                ctx.request_repaint();
            }
        })
    };

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()
        .expect("tokio runtime");
    runtime.spawn(backend::Backend::run(
        config.clone(),
        secrets.clone(),
        levels.clone(),
        emit,
        cmd_rx,
    ));

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("J.A.R.V.I.S.")
            .with_inner_size([1320.0, 800.0])
            .with_min_inner_size([720.0, 480.0]),
        ..Default::default()
    };
    let result = eframe::run_native(
        "jarvis",
        options,
        Box::new(move |cc| {
            ui::theme::install(&cc.egui_ctx);
            *ctx_slot.lock().unwrap() = Some(cc.egui_ctx.clone());
            #[allow(unused_mut)]
            let mut app = ui::JarvisApp::new(config, secrets, levels, cmd_tx, evt_rx);
            #[cfg(debug_assertions)]
            app.apply_preview();
            Ok(Box::new(app))
        }),
    );
    runtime.shutdown_background();
    result
}
