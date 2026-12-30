//! Browser audio playback with the same retry/volume semantics as the old JS UI.
//!
//! One intentional fix over the original: the old `attemptRetry` cleared
//! `isPlaying` *before* checking it, so its retry chain could never run. Here
//! a dedicated `wants_playing` flag tracks playback intent, so the retry
//! chain actually works.
//!
//! Additions for network outages (e.g. wifi-to-mobile handover):
//! - failures are retried with capped exponential backoff until the user
//!   pauses or switches station — never a fixed retry count, so an outage
//!   longer than one retry window still recovers when connectivity returns;
//! - a stall watchdog reconnects on *silent* starvation (dead socket, no
//!   error event — just `waiting`/`stalled` with no data flow);
//! - the direct/proxy source only swaps after repeated failures on the
//!   current source, and swaps back if the other source fails too: a
//!   handover kills every route at once, so one failure says nothing about
//!   which source is at fault and must not latch onto the server proxy;
//! - `reconnect()` reloads immediately on a fresh connection, wired to the
//!   OS `online` event in `app.rs`.
//!
//! Station switches are gapless: the previous stream keeps playing until the
//! new one fires its first `playing` event, and `is_playing` stays true
//! throughout, so there is neither a silence gap nor a play-button flicker.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use gloo_storage::{LocalStorage, Storage};
use gloo_timers::future::TimeoutFuture;
use leptos::prelude::*;
use wasm_bindgen::{closure::Closure, JsCast};
use wasm_bindgen_futures::JsFuture;
use web_sys::HtmlAudioElement;

use crate::models::{station_id, station_stream_url, Station};
use crate::utils::station_proxy_stream_url;

const VOLUME_KEY: &str = "radio-browser-plus-volume";
const MUTED_KEY: &str = "radio-browser-plus-muted";
/// First reconnect delay after a failure; each further consecutive failure
/// doubles it, capped — a handover takes seconds to settle, an outage of
/// unknown length must not hammer the station (or the proxy) either.
const RETRY_BASE_DELAY_MS: u32 = 3_000;
const RETRY_MAX_DELAY_MS: u32 = 30_000;
/// Consecutive failures on one source tolerated before trying the other
/// (2 = the failed attempt plus one retry on the same source).
const SOURCE_FAILURE_LIMIT: u32 = 2;
/// Starvation window: no data flow for this long while playback is wanted
/// forces a fresh connection (see `arm_stall_watchdog`).
const STALL_WINDOW_MS: u32 = 12_000;

/// Backoff for the `failures`-th consecutive failure (1-based): 3s, 6s, 12s,
/// 24s, then capped at `RETRY_MAX_DELAY_MS`.
fn retry_delay_ms(failures: u32) -> u32 {
    let shift = failures.saturating_sub(1).min(4);
    RETRY_BASE_DELAY_MS
        .checked_shl(shift)
        .unwrap_or(RETRY_MAX_DELAY_MS)
        .min(RETRY_MAX_DELAY_MS)
}

#[derive(Clone)]
pub struct Player {
    pub current: RwSignal<Option<Station>>,
    pub is_playing: RwSignal<bool>,
    pub loading: RwSignal<bool>,
    pub volume: RwSignal<f64>,
    pub muted: RwSignal<bool>,
    wants_playing: RwSignal<bool>,
    audio: Arc<Mutex<Option<HtmlAudioElement>>>,
    /// Element parked for gapless handoff: the previously-live stream, kept
    /// sounding until the newly adopted one proves itself. Always `None`
    /// outside the brief switch window; every path that can observe it
    /// (`play`, `pause`, first `play`/`error` of the new element) drains it.
    previous: Arc<Mutex<Option<HtmlAudioElement>>>,
    /// Consecutive failures since data last flowed (drives the backoff).
    retry_attempt: Arc<Mutex<u32>>,
    /// Consecutive failures on the current source (direct or proxy).
    source_failures: Arc<Mutex<u32>>,
    /// A delayed reconnect is already scheduled. One failure routinely
    /// arrives as several signals (error event, rejected `play()` promise,
    /// stall watchdog); only the first may count and schedule.
    retry_pending: Arc<Mutex<bool>>,
    retry_gen: Arc<Mutex<u64>>,
    /// Token of the latest load attempt; `play()` completions carrying an
    /// older token belong to a superseded attempt and are ignored.
    load_gen: Arc<Mutex<u64>>,
    /// Bumped on any sign of live data flow (`playing`/`progress`/`canplay`
    /// / successful `play()`); the stall watchdog compares against it.
    flow_tick: Arc<Mutex<u64>>,
    /// Generation counter ensuring a single stall watchdog at a time.
    stall_gen: Arc<Mutex<u64>>,
    /// True once the current station has been switched from its direct origin
    /// to the same-origin server proxy (reset for every newly played station).
    failover_active: Arc<Mutex<bool>>,
    /// Session-wide set of stations that needed the proxy (stream or artwork)
    /// so their cards can show the failover marker.
    failover: RwSignal<HashSet<String>>,
}

impl Player {
    pub fn new(failover: RwSignal<HashSet<String>>) -> Self {
        let saved_volume: f64 = LocalStorage::get(VOLUME_KEY).unwrap_or(1.0);
        let muted: bool = LocalStorage::get(MUTED_KEY).unwrap_or(false);
        Self {
            current: RwSignal::new(None),
            is_playing: RwSignal::new(false),
            loading: RwSignal::new(false),
            volume: RwSignal::new(saved_volume.clamp(0.0, 1.0)),
            muted: RwSignal::new(muted),
            wants_playing: RwSignal::new(false),
            audio: Arc::new(Mutex::new(None)),
            previous: Arc::new(Mutex::new(None)),
            retry_attempt: Arc::new(Mutex::new(0)),
            source_failures: Arc::new(Mutex::new(0)),
            retry_pending: Arc::new(Mutex::new(false)),
            retry_gen: Arc::new(Mutex::new(0)),
            load_gen: Arc::new(Mutex::new(0)),
            flow_tick: Arc::new(Mutex::new(0)),
            stall_gen: Arc::new(Mutex::new(0)),
            failover_active: Arc::new(Mutex::new(false)),
            failover,
        }
    }

    fn cancel_retry(&self) {
        *self.retry_gen.lock().unwrap() += 1;
        *self.retry_attempt.lock().unwrap() = 0;
        *self.source_failures.lock().unwrap() = 0;
        *self.retry_pending.lock().unwrap() = false;
        // Invalidate any in-flight `play()` completion from before the cancel.
        *self.load_gen.lock().unwrap() += 1;
    }

    fn note_flow(&self) {
        *self.flow_tick.lock().unwrap() += 1;
    }

    /// Sound is actually flowing (`playing` event, progress, or a resolved
    /// reload): the failure episode is over, so backoff and source
    /// accounting start from zero for the next one. Deliberately not tied
    /// to `canplay` alone — headers arriving before a drop must not reset
    /// the escalation to the other source.
    fn reset_failure_counts(&self) {
        *self.retry_attempt.lock().unwrap() = 0;
        *self.source_failures.lock().unwrap() = 0;
    }

    /// Begin a new load attempt and return its token.
    fn next_load_gen(&self) -> u64 {
        let mut token = self.load_gen.lock().unwrap();
        *token += 1;
        *token
    }

    fn is_current_load(&self, token: u64) -> bool {
        *self.load_gen.lock().unwrap() == token
    }

    /// Whether `element` is still the adopted audio element. A failure from a
    /// superseded element (the user switched stations meanwhile) must not
    /// touch the new station's playback, nor trigger its failover.
    fn is_adopted(&self, element: &HtmlAudioElement) -> bool {
        self.audio
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|current| current == element)
    }

    fn using_failover(&self) -> bool {
        *self.failover_active.lock().unwrap()
    }

    fn reset_stream_source(&self) {
        *self.failover_active.lock().unwrap() = false;
    }

    /// The source currently in effect: the direct origin, or the same-origin
    /// server proxy while `failover_active` (see `toggle_stream_source`).
    fn stream_url_for(&self, station: &Station) -> Option<String> {
        if self.using_failover() {
            station_proxy_stream_url(station).or_else(|| station_stream_url(station))
        } else {
            station_stream_url(station)
        }
    }

    /// Swap the current source (direct <-> server proxy) for the next attempt.
    /// Called only after repeated failures on the current source, so a
    /// transient outage retries the same source first; if the other source
    /// fails just as often, the following swap comes back here. No-op when
    /// the target source has no URL for this station.
    fn toggle_stream_source(&self) {
        let Some(station) = self.current.get_untracked() else {
            return;
        };
        if self.using_failover() {
            if station_stream_url(&station).is_some() {
                *self.failover_active.lock().unwrap() = false;
            }
            return;
        }
        if station_proxy_stream_url(&station).is_some() {
            *self.failover_active.lock().unwrap() = true;
            if let Some(id) = station_id(&station) {
                self.failover.update(|set| {
                    set.insert(id);
                });
            }
        }
    }

    /// Watch for a silent stall (no data flow, no error event — the classic
    /// wifi-to-mobile handover: the socket dies quietly and the element just
    /// starves). If nothing flows for the whole window while playback is
    /// wanted, force a fresh connection, then re-arm so a persistent outage
    /// keeps recovering on its own until the user pauses. Single-flight via
    /// `stall_gen`; any data flow cancels it via `flow_tick`.
    fn arm_stall_watchdog(&self) {
        *self.stall_gen.lock().unwrap() += 1;
        let r#gen = *self.stall_gen.lock().unwrap();
        let flow = *self.flow_tick.lock().unwrap();
        let this = self.clone();
        leptos::task::spawn_local(async move {
            TimeoutFuture::new(STALL_WINDOW_MS).await;
            if *this.stall_gen.lock().unwrap() != r#gen {
                return;
            }
            if !this.wants_playing.get_untracked() {
                return;
            }
            if *this.flow_tick.lock().unwrap() != flow {
                return;
            }
            this.schedule_retry();
            this.arm_stall_watchdog();
        });
    }

    fn disarm_stall_watchdog(&self) {
        *self.stall_gen.lock().unwrap() += 1;
    }

    /// Immediately re-establish the current stream on a fresh connection.
    /// Used when the OS reports connectivity back; no-op when idle.
    pub fn reconnect(&self) {
        if self.wants_playing.get_untracked() && self.current.get_untracked().is_some() {
            // The OS also reports `online` for network changes the stream
            // survived: leave a sounding stream alone (a silent stall that
            // has not surfaced as buffering yet is the watchdog's job).
            if self.is_playing.get_untracked()
                && !self.loading.get_untracked()
                && !*self.retry_pending.lock().unwrap()
            {
                return;
            }
            // Connectivity returned: drop any pending backoff and reload the
            // current source on a fresh connection right away (the old socket
            // died with the old network). If this attempt still fails, the
            // retry loop re-decides from a clean slate; if it fires too
            // early, backoff absorbs that instead of giving up.
            self.cancel_retry();
            self.arm_stall_watchdog();
            self.reload_current();
        }
    }

    /// Detach an element's handlers so its late events can no longer touch
    /// player state. A parked element stays dumb but audible until teardown.
    fn detach(audio: &HtmlAudioElement) {
        audio.set_onplay(None);
        audio.set_onpause(None);
        audio.set_onended(None);
        audio.set_onwaiting(None);
        audio.set_oncanplay(None);
        audio.set_onprogress(None);
        audio.set_onstalled(None);
        audio.set_onerror(None);
    }

    /// Detach handlers, stop, and release an element.
    fn silence(audio: &HtmlAudioElement) {
        Self::detach(audio);
        let _ = audio.pause();
        audio.set_src("");
    }

    /// Drain a parked handoff element, silencing it if still present.
    /// `Option::take` makes this a one-shot: only the first caller wins.
    fn teardown_previous(&self) {
        if let Some(prev) = self.previous.lock().unwrap().take() {
            Self::silence(&prev);
        }
    }

    /// Load a station into the player controls without starting playback.
    pub fn load_station(&self, station: Station) {
        self.cancel_retry();
        self.disarm_stall_watchdog();
        self.reset_stream_source();
        let Some(stream) = self.stream_url_for(&station) else {
            return;
        };
        let Ok(audio) = HtmlAudioElement::new_with_src(&stream) else {
            return;
        };

        self.teardown_previous();
        if let Some(current) = self.audio.lock().unwrap().take() {
            Self::silence(&current);
        }
        audio.set_volume(if self.muted.get_untracked() {
            0.0
        } else {
            self.volume.get_untracked()
        });
        self.attach_handlers(&audio);
        *self.audio.lock().unwrap() = Some(audio);
        self.current.set(Some(station));
        self.wants_playing.set(false);
        self.is_playing.set(false);
        self.loading.set(false);
    }

    pub fn play(&self, station: Station) {
        self.cancel_retry();
        self.reset_stream_source();
        // Fresh baseline; the watchdog arms below and cancels itself on flow.
        self.note_flow();
        self.arm_stall_watchdog();

        let Some(stream) = self.stream_url_for(&station) else {
            return;
        };
        let audio = match HtmlAudioElement::new_with_src(&stream) {
            Ok(a) => a,
            Err(_) => return,
        };
        audio.set_volume(if self.muted.get_untracked() {
            0.0
        } else {
            self.volume.get_untracked()
        });

        // Park the live element instead of stopping it: it keeps sounding
        // until the new stream's first `playing` event completes the handoff
        // (or its first error aborts into the retry path). Its handlers are
        // detached up front so nothing it does meanwhile (e.g. ending
        // naturally mid-handoff) can corrupt player state.
        self.teardown_previous();
        let live = self.audio.lock().unwrap().replace(audio.clone());
        if let Some(ref prev) = live {
            Self::detach(prev);
        }
        *self.previous.lock().unwrap() = live;

        self.current.set(Some(station.clone()));
        self.wants_playing.set(true);
        // Stays true across the switch: audio never stops in the success
        // case, so the button must not flicker to "not playing".
        self.is_playing.set(true);
        self.loading.set(true);
        self.attach_handlers(&audio);

        let this = self.clone();
        let element = audio.clone();
        let r#gen = self.next_load_gen();
        leptos::task::spawn_local(async move {
            let failed = match audio.play() {
                Ok(promise) => JsFuture::from(promise).await.is_err(),
                Err(_) => true,
            };
            // A superseded attempt (pause / reconnect / newer load) must not
            // tear down or retry the attempt that replaced it.
            if failed && this.is_current_load(r#gen) {
                this.teardown_previous();
                if this.is_adopted(&element) {
                    this.schedule_retry();
                }
            }
        });
    }

    fn attach_handlers(&self, audio: &HtmlAudioElement) {
        let this = self.clone();
        let on_play = Closure::wrap(Box::new(move || {
            // First `playing` of a fresh element completes any pending
            // handoff; later ones (e.g. after resume) find nothing to do.
            this.teardown_previous();
            // Guarded: a pause issued while buffering must win over the
            // still-resolving play promise.
            if this.wants_playing.get_untracked() {
                this.is_playing.set(true);
            }
            this.loading.set(false);
            this.note_flow();
            this.reset_failure_counts();
        }) as Box<dyn Fn()>);
        audio.set_onplay(Some(on_play.as_ref().unchecked_ref()));
        on_play.forget();

        let this = self.clone();
        let on_pause = Closure::wrap(Box::new(move || {
            // A pause the player itself caused (src swap during reconnect)
            // must not flip the UI while playback is still wanted; a user
            // pause clears `wants_playing` first, so it still lands here.
            if !this.wants_playing.get_untracked() {
                this.is_playing.set(false);
                this.loading.set(false);
            }
        }) as Box<dyn Fn()>);
        audio.set_onpause(Some(on_pause.as_ref().unchecked_ref()));
        on_pause.forget();

        let this = self.clone();
        let on_ended = Closure::wrap(Box::new(move || {
            this.wants_playing.set(false);
            this.is_playing.set(false);
            this.loading.set(false);
        }) as Box<dyn Fn()>);
        audio.set_onended(Some(on_ended.as_ref().unchecked_ref()));
        on_ended.forget();

        let this = self.clone();
        let on_waiting = Closure::wrap(Box::new(move || {
            if this.wants_playing.get_untracked() {
                this.loading.set(true);
                this.arm_stall_watchdog();
            }
        }) as Box<dyn Fn()>);
        audio.set_onwaiting(Some(on_waiting.as_ref().unchecked_ref()));
        on_waiting.forget();

        let this = self.clone();
        let on_canplay = Closure::wrap(Box::new(move || {
            this.loading.set(false);
            this.note_flow();
        }) as Box<dyn Fn()>);
        audio.set_oncanplay(Some(on_canplay.as_ref().unchecked_ref()));
        on_canplay.forget();

        let this = self.clone();
        let on_progress = Closure::wrap(Box::new(move || {
            this.note_flow();
            this.reset_failure_counts();
        }) as Box<dyn Fn()>);
        audio.set_onprogress(Some(on_progress.as_ref().unchecked_ref()));
        on_progress.forget();

        let this = self.clone();
        let on_stalled = Closure::wrap(Box::new(move || {
            // Network stopped delivering (wifi-to-mobile handover classic):
            // start/refresh the starvation watchdog.
            this.arm_stall_watchdog();
        }) as Box<dyn Fn()>);
        audio.set_onstalled(Some(on_stalled.as_ref().unchecked_ref()));
        on_stalled.forget();

        let this = self.clone();
        let failed_element = audio.clone();
        let on_error = Closure::wrap(Box::new(move || {
            // A superseded element's late error must not abort the handoff
            // or retry state of the element that replaced it.
            if !this.is_adopted(&failed_element) {
                return;
            }
            // Abort a pending handoff: the parked element must not keep
            // sounding behind a failed switch, and the retry path below takes
            // over the adopted element.
            this.teardown_previous();
            this.schedule_retry();
        }) as Box<dyn Fn()>);
        audio.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        on_error.forget();
    }

    /// Schedule the next reconnect attempt after a failure. Retries continue
    /// with capped backoff until paused or switched away — an outage can
    /// outlast any fixed retry window (wifi-to-mobile handover takes its
    /// time), and connectivity returning is exactly when `reconnect()` or
    /// the next scheduled attempt lands. The source swaps only after
    /// `SOURCE_FAILURE_LIMIT` failures on it (see `toggle_stream_source`).
    fn schedule_retry(&self) {
        if !self.wants_playing.get_untracked() {
            self.is_playing.set(false);
            self.loading.set(false);
            return;
        }
        // Single-flight per episode: an error event, a rejected play()
        // promise and the stall watchdog report the same failure severally.
        // Counting each would burn the backoff sequence (and swap sources)
        // on signals from one dead connection.
        if *self.retry_pending.lock().unwrap() {
            return;
        }
        *self.retry_pending.lock().unwrap() = true;
        // Playback is still wanted, so the transport stays in its "playing"
        // (stop) state with the spinner showing, instead of offering a
        // resume that fights the pending reconnect.
        self.is_playing.set(true);
        self.loading.set(true);

        let failures = {
            let mut failures = self.retry_attempt.lock().unwrap();
            *failures = failures.saturating_add(1);
            *failures
        };
        let swap = {
            let mut source_failures = self.source_failures.lock().unwrap();
            *source_failures = source_failures.saturating_add(1);
            let swap = *source_failures >= SOURCE_FAILURE_LIMIT;
            if swap {
                *source_failures = 0;
            }
            swap
        };
        if swap {
            self.toggle_stream_source();
        }

        *self.retry_gen.lock().unwrap() += 1;
        let r#gen = *self.retry_gen.lock().unwrap();
        let this = self.clone();
        leptos::task::spawn_local(async move {
            TimeoutFuture::new(retry_delay_ms(failures)).await;
            if *this.retry_gen.lock().unwrap() != r#gen {
                return;
            }
            *this.retry_pending.lock().unwrap() = false;
            if !this.wants_playing.get_untracked() {
                return;
            }
            this.reload_current();
        });
    }

    /// Reload the adopted element from the source mode currently in effect
    /// (direct or server-proxied) and resume playback.
    fn reload_current(&self) {
        let (audio_opt, station_opt) = (
            self.audio.lock().unwrap().clone(),
            self.current.get_untracked(),
        );
        let (Some(audio), Some(station)) = (audio_opt, station_opt) else {
            self.loading.set(false);
            return;
        };
        let Some(stream) = self.stream_url_for(&station) else {
            self.loading.set(false);
            return;
        };
        self.loading.set(true);
        // The attempt may hang without any event (proxy waiting on upstream
        // headers, dead socket after a handover): the watchdog is the only
        // thing that notices, so every attempt arms it.
        self.arm_stall_watchdog();
        audio.set_src(&stream);
        let this = self.clone();
        let element = audio.clone();
        let r#gen = self.next_load_gen();
        leptos::task::spawn_local(async move {
            let failed = match audio.play() {
                Ok(promise) => JsFuture::from(promise).await.is_err(),
                Err(_) => true,
            };
            if !this.is_current_load(r#gen) {
                return;
            }
            if failed {
                if this.is_adopted(&element) {
                    this.schedule_retry();
                }
            } else if this.wants_playing.get_untracked() {
                this.is_playing.set(true);
                this.note_flow();
                this.reset_failure_counts();
            }
        });
    }

    pub fn pause(&self) {
        self.cancel_retry();
        self.disarm_stall_watchdog();
        // Also stop a parked handoff element, otherwise it would keep
        // sounding with no remaining handle on it.
        self.teardown_previous();
        self.wants_playing.set(false);
        self.loading.set(false);
        if let Some(audio) = self.audio.lock().unwrap().as_ref() {
            let _ = audio.pause();
        }
        self.is_playing.set(false);
    }

    pub fn resume(&self) {
        let audio = self.audio.lock().unwrap().clone();
        let Some(audio) = audio else { return };
        if self.current.get_untracked().is_none() {
            return;
        }
        self.wants_playing.set(true);
        self.cancel_retry();
        // The element may be mid-starve: arm the watchdog (exits fast on flow).
        self.arm_stall_watchdog();
        self.is_playing.set(true);
        self.loading.set(true);
        let this = self.clone();
        let element = audio.clone();
        let r#gen = self.next_load_gen();
        leptos::task::spawn_local(async move {
            let failed = match audio.play() {
                Ok(promise) => JsFuture::from(promise).await.is_err(),
                Err(_) => true,
            };
            if !this.is_current_load(r#gen) {
                return;
            }
            if failed {
                if this.is_adopted(&element) {
                    this.schedule_retry();
                }
            } else if this.wants_playing.get_untracked() {
                this.is_playing.set(true);
                this.loading.set(false);
            }
        });
    }

    pub fn set_volume(&self, value: f64) {
        let clamped = value.clamp(0.0, 1.0);
        self.muted.set(false);
        let _ = LocalStorage::set(MUTED_KEY, false);
        self.volume.set(clamped);
        let _ = LocalStorage::set(VOLUME_KEY, clamped);
        if let Some(audio) = self.audio.lock().unwrap().as_ref() {
            audio.set_volume(clamped);
        }
    }

    pub fn toggle_mute(&self) {
        let muted = !self.muted.get_untracked();
        self.muted.set(muted);
        let _ = LocalStorage::set(MUTED_KEY, muted);
        if let Some(audio) = self.audio.lock().unwrap().as_ref() {
            audio.set_volume(if muted {
                0.0
            } else {
                self.volume.get_untracked()
            });
        }
    }
}
