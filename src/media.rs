//! Membaca dan mengendalikan lagu yang sedang diputar lewat sesi media Windows
//! (Spotify, YouTube di browser, dan pemutar lain yang mendukungnya).
use crate::Msg;
use std::sync::{atomic::{AtomicU64, Ordering}, mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tao::event_loop::EventLoopProxy;
use windows::core::Result;
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Storage::Streams::DataReader;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::*;

type Art = Arc<Mutex<Vec<u8>>>;

fn cursor_inside(hwnd: isize) -> bool {
    unsafe {
        let (mut p, mut r) = (POINT::default(), RECT::default());
        let _ = GetCursorPos(&mut p);
        let _ = GetWindowRect(HWND(hwnd as _), &mut r);
        p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
    }
}

#[derive(Default)]
struct PlaybackTracker {
    key: String,
    position: Option<f64>,
    changed_at: Option<Instant>,
}

fn effective_playing(reported: bool, key: &str, position: f64, duration: f64, now: Instant, tracker: &mut PlaybackTracker) -> bool {
    if !reported {
        tracker.key.clear();
        tracker.position = None;
        tracker.changed_at = None;
        return false;
    }
    if tracker.key != key {
        tracker.key = key.to_owned();
        tracker.position = Some(position);
        tracker.changed_at = Some(now);
        return true;
    }
    if duration > 0.0 && position >= duration - 0.2 {
        return false;
    }
    if tracker.position.is_none_or(|last| position - last > 0.05 || position < last - 1.0) {
        tracker.changed_at = Some(now);
    }
    tracker.position = Some(position);
    tracker.changed_at.is_some_and(|changed| now.duration_since(changed) <= Duration::from_millis(450))
}

fn playing(s: &Session) -> bool {
    s.GetPlaybackInfo().and_then(|i| i.PlaybackStatus()).is_ok_and(|x| x == Status::Playing)
}

fn pick(m: &Manager) -> Option<Session> {
    let cur = m.GetCurrentSession().ok();
    prefer_current(cur, || m.GetSessions().ok().and_then(|l| l.into_iter().find(playing)))
}

fn prefer_current<T>(current: Option<T>, fallback: impl FnOnce() -> Option<T>) -> Option<T> {
    // Windows' current session is authoritative even while paused/stopped.
    // Never replace it with another stale/playing session just because its
    // metadata or playback state looks more active.
    current.or_else(fallback)
}

fn thumbnail(s: &Session) -> Result<Vec<u8>> {
    let st = s.TryGetMediaPropertiesAsync()?.join()?.Thumbnail()?.OpenReadAsync()?.join()?;
    let len = st.Size()? as u32;
    let rd = DataReader::CreateDataReader(&st)?;
    rd.LoadAsync(len)?.join()?;
    let mut buf = vec![0; len as usize];
    rd.ReadBytes(&mut buf)?;
    Ok(buf)
}

fn describe(s: &Session, reported_playing: bool, tracker: &mut PlaybackTracker) -> Result<(String, serde_json::Value)> {
    let p = s.TryGetMediaPropertiesAsync()?.join()?;
    let (title, artist) = (p.Title()?.to_string(), p.Artist()?.to_string());
    let (mut pos, mut dur, mut raw_pos) = (0.0, 0.0, 0.0);
    if let Ok(t) = s.GetTimelineProperties() {
        dur = t.EndTime()?.Duration as f64 / 1e7;
        raw_pos = t.Position()?.Duration as f64 / 1e7;
        pos = raw_pos;
        let upd = t.LastUpdatedTime()?.UniversalTime as f64 / 1e7 - 11_644_473_600.0;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64();
        if reported_playing && upd > 0.0 && now > upd {
            pos += now - upd;
        }
        if dur > 0.0 {
            pos = pos.min(dur);
        }
    }
    let source = s.SourceAppUserModelId().map(|value| value.to_string()).unwrap_or_default();
    let key = format!("{source}\n{title}\n{artist}");
    let play = effective_playing(reported_playing, &key, raw_pos, dur, Instant::now(), tracker);
    Ok((
        format!("{title}\n{artist}"),
        serde_json::json!({"title": title, "artist": artist, "play": play, "pos": pos, "dur": dur}),
    ))
}

fn control(s: &Session, c: &str, t: f64) -> Result<()> {
    match c {
        "toggle" => s.TryTogglePlayPauseAsync()?.join()?,
        "next" => s.TrySkipNextAsync()?.join()?,
        "prev" => s.TrySkipPreviousAsync()?.join()?,
        "seek" => s.TryChangePlaybackPositionAsync((t * 1e7) as i64)?.join()?,
        _ => false,
    };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::prefer_current;

    #[test]
    fn paused_current_session_wins_over_another_playing_session() {
        let selected = prefer_current(Some(("current", false)), || Some(("other", true)));
        assert_eq!(selected, Some(("current", false)));
    }
    #[test]
    fn playing_fallback_is_used_only_when_no_current_session_exists() {
        let selected = prefer_current(None::<(&str, bool)>, || Some(("playing", true)));
        assert_eq!(selected, Some(("playing", true)));
    }

    #[test]
    fn absent_current_and_fallback_sessions_stay_absent() {
        let selected = prefer_current(None::<&str>, || None);
        assert_eq!(selected, None);
    }
}

pub fn start(proxy: EventLoopProxy<Msg>, hwnd: isize) -> (Art, mpsc::Sender<(String, f64)>) {
    let art: Art = Default::default();
    let (tx, rx) = mpsc::channel::<(String, f64)>();
    let tx_events = tx.clone();
    let shared = art.clone();
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let mut manager = None;
        let mut watched: Option<(Session, i64)> = None;
        let event_tx = tx_events;
        let mut last_playing = None;
        let mut playback = PlaybackTracker::default();
        let status_generation = Arc::new(AtomicU64::new(0));
        let (mut key, mut ver, mut tries) = (String::new(), 0u32, 0);
        loop {
            if manager.is_none() {
                manager = Manager::RequestAsync().and_then(|r| r.join()).ok();
            }
            // Session status is checked promptly after controls; metadata polling stays
            // at its prior cadence to avoid blocking UI with repeated async property fetches.
            let current = manager.as_ref().and_then(pick);
            if watched.as_ref().map(|(s, _)| s) != current.as_ref() {
                if let Some((s, token)) = watched.take() {
                    let _ = s.RemovePlaybackInfoChanged(token);
                }
                if let Some(s) = current.as_ref() {
                    let wake = event_tx.clone();
                    let notify = proxy.clone();
                    let observed = s.clone();
                    let generation = status_generation.clone();
                    let handler = TypedEventHandler::<Session, windows::Media::Control::PlaybackInfoChangedEventArgs>::new(move |_, _| {
                        // Publish directly from the Windows notification. Metadata and
                        // artwork requests on the worker must not delay a pause.
                        let status = playing(&observed);
                        let sequence = generation.fetch_add(1, Ordering::SeqCst) + 1;
                        let inside = cursor_inside(hwnd);
                        let _ = notify.send_event(Msg::Js(format!("window.onPlaybackState&&onPlaybackState({status},{inside},{sequence})")));
                        let _ = wake.send(("__playback_changed".into(), 0.0));
                        Ok(())
                    });
                    if let Ok(token) = s.PlaybackInfoChanged(&handler) {
                        watched = Some((s.clone(), token));
                    }
                }
            }
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok((c, _)) if c == "__playback_changed" => {}
                Ok((c, t)) => {
                if let Some(s) = manager.as_ref().and_then(pick) {
                    let _ = control(&s, &c, t);
                    // Immediately query and publish the authoritative result after
                    // MadNotch controls playback instead of waiting for the poll tick.
                    // The normal snapshot below publishes the post-command state.
                    // Do not send a preliminary pulse from this path: controls can
                    // complete before the session has committed its new status.
                last_playing = None;
                }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => return,
            }
            let generation_before_read = status_generation.load(Ordering::SeqCst);
            let session = manager.as_ref().and_then(pick);
            let status = session.as_ref().map(playing);
            let effective_status = status == Some(true);
            let generation_after_status = status_generation.load(Ordering::SeqCst);
            // Publish status before asynchronous metadata/artwork requests.
            let mut generation_for_snapshot = generation_after_status;
            if generation_after_status == generation_before_read && last_playing != Some(effective_status) {
                last_playing = Some(effective_status);
                // Stamp the poll-derived state so an older delayed session callback
                // cannot restore its previous state after this snapshot.
                generation_for_snapshot = status_generation.fetch_add(1, Ordering::SeqCst) + 1;
                let inside = cursor_inside(hwnd);
                if proxy.send_event(Msg::Js(format!("window.onPlaybackState&&onPlaybackState({effective_status},{inside},{generation_for_snapshot})"))).is_err() {
                    return;
                }
            }
            let info = session.and_then(|s| {
                if status_generation.load(Ordering::SeqCst) != generation_after_status {
                    return None;
                }
                let reported_playing = status.unwrap_or(false);
                let Ok((k, mut j)) = describe(&s, reported_playing, &mut playback) else {
                    // Property retrieval can transiently fail while a player is
                    // changing sessions. Preserve the last confirmed state instead
                    // of converting this polling miss into a pause notification.
                    return None;
                };

                if k != key {
                    key = k;
                    tries = 5; // sampul sering datang belakangan
                    shared.lock().unwrap().clear();
                    ver += 1;
                }
                if tries > 0 {
                    tries -= 1;
                    if let Ok(b) = thumbnail(&s) {
                        let mut a = shared.lock().unwrap();
                        if *a != b {
                            *a = b;
                            ver += 1;
                        }
                    }
                }
                let has = !shared.lock().unwrap().is_empty();
                j["art"] = if has { format!("/art?{ver}").into() } else { "".into() };
                Some(j)
            });

            let calendar_fallback = !effective_status && info.is_none();
            let js = info.map_or("null".to_string(), |j| j.to_string());
            if status_generation.load(Ordering::SeqCst) != generation_after_status {
                continue;
            }
            let sequence = generation_for_snapshot;
            let inside = cursor_inside(hwnd);
            if proxy.send_event(Msg::Js(format!("window.onNative&&onNative({js},{inside},{sequence},{calendar_fallback})"))).is_err() {
                return;
            }

        }
    });
    (art, tx)
}
