//! Settings → Gizlet Account's AI rows: whether apps may use AI, whether the
//! account connected an AI provider on the site, and the test.

use gizlet_launcher::account::Device;
use gizlet_launcher::ai::{check::Clip, AiSettings};
use gizlet_launcher::gizlet_io::Error;
use gizlet_launcher::settings::Language;
use gizlet_launcher::BgWriter;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;

/// How long the site's answer about the provider is shown before asking again.
const RECHECK_SECONDS: f64 = 60.0;

/// What the site says about the account's AI provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Checking,
    Connected,
    Unlinked,
    /// The handheld is not signed in, or the site no longer knows its session.
    SignedOut,
    /// The site could not be asked.
    Unknown,
}

pub struct AiUi {
    prefix: PathBuf,
    /// Whether apps may use AI, as saved.
    pub enabled: bool,
    provider: Option<Provider>,
    checked_at: f64,
    signed_in: bool,
    checking: Option<Receiver<Provider>>,
    testing: Option<Receiver<Result<Clip, String>>>,
    /// Why the last test failed, until the next one.
    pub failure: Option<String>,
    /// The test's speech, for the main loop to play.
    clip: Option<Clip>,
    writer: Option<Arc<BgWriter>>,
}

impl AiUi {
    pub fn with_writer(prefix: PathBuf, writer: Option<Arc<BgWriter>>) -> AiUi {
        AiUi {
            enabled: AiSettings::load(&prefix).enabled,
            prefix,
            provider: None,
            checked_at: 0.0,
            signed_in: false,
            checking: None,
            testing: None,
            failure: None,
            clip: None,
            writer,
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) -> std::io::Result<()> {
        let settings = AiSettings { enabled };
        if let Some(writer) = &self.writer {
            let bytes = serde_json::to_vec(&settings)?;
            writer.write_atomic(AiSettings::path(&self.prefix), bytes);
        } else {
            settings.save(&self.prefix)?;
        }
        self.enabled = enabled;
        Ok(())
    }

    /// What to show about the provider; `None` before it was asked.
    pub fn provider(&self) -> Option<Provider> {
        if self.checking.is_some() {
            Some(Provider::Checking)
        } else {
            self.provider
        }
    }

    pub fn testing(&self) -> bool {
        self.testing.is_some()
    }

    /// Whether a spinner turns.
    pub fn busy(&self) -> bool {
        self.checking.is_some() || self.testing.is_some()
    }

    /// While the page is shown: asks the site about the provider, again once
    /// the answer is a minute old or the handheld signed in or out.
    pub fn refresh(&mut self, device: &Device, signed_in: bool, now: f64) {
        if signed_in != self.signed_in {
            self.signed_in = signed_in;
            self.provider = None;
            self.checking = None;
        }
        if !signed_in {
            self.provider = Some(Provider::SignedOut);
            return;
        }
        if self.checking.is_some() || (self.provider.is_some() && now - self.checked_at < RECHECK_SECONDS) {
            return;
        }
        self.checked_at = now;
        let (send, receive) = mpsc::channel();
        self.checking = Some(receive);
        let device = device.clone();
        std::thread::spawn(move || {
            let _ = send.send(match device.ai_provider_connected() {
                Ok(true) => Provider::Connected,
                Ok(false) => Provider::Unlinked,
                Err(Error::Api { status: 401, .. }) => Provider::SignedOut,
                Err(_) => Provider::Unknown,
            });
        });
    }

    pub fn start_test(&mut self, lang: Language) {
        if self.testing.is_some() {
            return;
        }
        self.failure = None;
        let (send, receive) = mpsc::channel();
        self.testing = Some(receive);
        std::thread::spawn(move || {
            let _ = send.send(gizlet_launcher::ai::check::run(lang));
        });
    }

    /// Takes in what the workers finished: whether anything changed, and
    /// whether a test just passed.
    pub fn poll(&mut self) -> (bool, bool) {
        let mut changed = false;
        if let Some(checking) = &self.checking {
            match checking.try_recv() {
                Ok(provider) => {
                    self.provider = Some(provider);
                    self.checking = None;
                    changed = true;
                }
                Err(TryRecvError::Disconnected) => {
                    self.provider = Some(Provider::Unknown);
                    self.checking = None;
                    changed = true;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        let mut passed = false;
        if let Some(testing) = &self.testing {
            let outcome = match testing.try_recv() {
                Ok(outcome) => Some(outcome),
                Err(TryRecvError::Disconnected) => Some(Err("the test stopped".into())),
                Err(TryRecvError::Empty) => None,
            };
            if let Some(outcome) = outcome {
                self.testing = None;
                changed = true;
                match outcome {
                    Ok(clip) => {
                        self.clip = Some(clip);
                        passed = true;
                    }
                    Err(why) => self.failure = Some(why),
                }
            }
        }
        (changed, passed)
    }

    pub fn take_clip(&mut self) -> Option<Clip> {
        self.clip.take()
    }
}
