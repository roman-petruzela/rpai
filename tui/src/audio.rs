//! Sequential speech playback.
//!
//! Two tasks form a pipeline: one synthesizes sentences through the backend
//! (`/api/tts`) while the other plays finished clips in order, so the next
//! sentence is usually ready when the current one ends. Playback uses a
//! system audio player chosen from a fixed list or `JARVIS_AUDIO_PLAYER`;
//! no command is ever derived from model output.

use std::{
    path::PathBuf,
    process::Stdio,
    sync::atomic::{AtomicU64, Ordering},
};
use tokio::{
    process::Command,
    sync::mpsc::{self, UnboundedSender},
    task::JoinHandle,
};

use crate::{api::Client, app::AppEvent};

/// Clips synthesized ahead of playback.
const READY_CLIPS: usize = 3;
const CANDIDATES: &[&[&str]] = &[
    &["pw-play"],
    &["paplay"],
    &["aplay", "-q"],
    &["ffplay", "-nodisp", "-autoexit", "-loglevel", "quiet"],
];

static CLIP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub enum AudioEvent {
    ClipStarted,
    ClipFinished,
    Error(String),
}

#[derive(Clone)]
pub struct Player {
    program: String,
    args: Vec<String>,
}

impl Player {
    /// `JARVIS_AUDIO_PLAYER` (program plus optional arguments, the file path
    /// is appended) or the first available known player.
    pub fn detect() -> Option<Self> {
        if let Ok(custom) = std::env::var("JARVIS_AUDIO_PLAYER") {
            let mut parts = custom.split_whitespace().map(str::to_string);
            let program = parts.next()?;
            return Some(Self {
                program,
                args: parts.collect(),
            });
        }
        CANDIDATES.iter().find(|c| in_path(c[0])).map(|c| Self {
            program: c[0].to_string(),
            args: c[1..].iter().map(|s| s.to_string()).collect(),
        })
    }

    pub fn name(&self) -> &str {
        &self.program
    }

    async fn play(&self, path: &PathBuf) -> Result<(), String> {
        let status = Command::new(&self.program)
            .args(&self.args)
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // Aborting the task (cancel) also stops the sound.
            .kill_on_drop(true)
            .status()
            .await
            .map_err(|e| format!("{}: {e}", self.program))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("{} exited with {status}", self.program))
        }
    }
}

fn in_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
}

/// Temporary file removed when dropped, including on cancellation.
struct TempClip(PathBuf);

impl Drop for TempClip {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub struct Speaker {
    sentences: UnboundedSender<String>,
    tasks: [JoinHandle<()>; 2],
}

impl Speaker {
    pub fn start(client: Client, player: Player, events: UnboundedSender<AppEvent>) -> Self {
        let (sentences, mut sentence_rx) = mpsc::unbounded_channel::<String>();
        let (clips, mut clip_rx) = mpsc::channel::<Vec<u8>>(READY_CLIPS);

        let synth_events = events.clone();
        let synthesizer = tokio::spawn(async move {
            while let Some(sentence) = sentence_rx.recv().await {
                match client.synthesize(&sentence).await {
                    Ok(audio) => {
                        if clips.send(audio).await.is_err() {
                            return;
                        }
                    }
                    Err(error) => {
                        let _ = synth_events
                            .send(AppEvent::Audio(AudioEvent::Error(error.to_string())));
                    }
                }
            }
        });

        let playback = tokio::spawn(async move {
            while let Some(audio) = clip_rx.recv().await {
                let id = CLIP_COUNTER.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir()
                    .join(format!("jarvis-tts-{}-{id}.wav", std::process::id()));
                if let Err(error) = tokio::fs::write(&path, &audio).await {
                    let _ = events.send(AppEvent::Audio(AudioEvent::Error(error.to_string())));
                    continue;
                }
                let clip = TempClip(path);
                let _ = events.send(AppEvent::Audio(AudioEvent::ClipStarted));
                let result = player.play(&clip.0).await;
                let _ = events.send(AppEvent::Audio(AudioEvent::ClipFinished));
                if let Err(error) = result {
                    let _ = events.send(AppEvent::Audio(AudioEvent::Error(error)));
                }
            }
        });

        Self {
            sentences,
            tasks: [synthesizer, playback],
        }
    }

    pub fn speak(&self, sentence: String) {
        // Fails only after `stop`, when the speaker is being replaced.
        let _ = self.sentences.send(sentence);
    }

    /// Stops synthesis and playback immediately and discards queued speech.
    pub fn stop(self) {
        for task in self.tasks {
            task.abort();
        }
    }
}
