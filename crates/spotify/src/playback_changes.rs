use crate::PlaybackChange;
use anyhow::{Context as _, Result};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use objc2_app_kit::NSWorkspace;
use objc2_core_foundation::{
    CFDictionary, CFNotificationCenter, CFNotificationName, CFNotificationSuspensionBehavior,
    CFString,
};
use objc2_foundation::NSString;
use std::ffi::c_void;

const APP_ID: &str = "com.spotify.client";
const CHANGE_NOTIFICATION: &str = "com.spotify.client.PlaybackStateChanged";

/// Whether the Spotify app is on this Mac.
pub(crate) fn is_installed() -> bool {
    NSWorkspace::sharedWorkspace()
        .URLForApplicationWithBundleIdentifier(&NSString::from_str(APP_ID))
        .is_some()
}

/// Spotify tells every app when it plays something else, so there is no need to keep asking it.
pub(crate) fn listen() -> Result<UnboundedReceiver<PlaybackChange>> {
    let center = CFNotificationCenter::distributed_center()
        .context("macOS has no notification center for this process")?;
    let (sender, receiver) = unbounded();
    // Never freed, because the notifications arrive for as long as the app runs.
    let sender: &'static UnboundedSender<PlaybackChange> = Box::leak(Box::new(sender));

    // SAFETY: `on_change` has the signature that is expected, and gets `sender`, which lives
    // forever, as its observer.
    unsafe {
        center.add_observer(
            (sender as *const UnboundedSender<PlaybackChange>).cast(),
            Some(on_change),
            Some(&CFString::from_static_str(CHANGE_NOTIFICATION)),
            std::ptr::null(),
            // Otherwise the song would stay the same while another app is in front.
            CFNotificationSuspensionBehavior::DeliverImmediately,
        );
    }
    Ok(receiver)
}

unsafe extern "C-unwind" fn on_change(
    _: *mut CFNotificationCenter,
    observer: *mut c_void,
    _: *const CFNotificationName,
    _: *const c_void,
    details: *const CFDictionary,
) {
    // SAFETY: The observer is the sender that `listen` leaked.
    let sender = unsafe { &*observer.cast::<UnboundedSender<PlaybackChange>>() };
    // SAFETY: The details are null or a dictionary that is valid during this call. Notifications
    // between apps can only hold property lists, whose keys are strings.
    let state = unsafe { details.as_ref() }.and_then(|details| {
        let details =
            unsafe { details.cast_unchecked::<CFString, objc2_core_foundation::CFType>() };
        details
            .get(&CFString::from_static_str("Player State"))?
            .downcast::<CFString>()
            .ok()
            .map(|state| state.to_string())
    });
    let change = if state.as_deref() == Some("Stopped") {
        PlaybackChange::Stopped
    } else {
        PlaybackChange::Changed
    };
    if sender.unbounded_send(change).is_err() {
        log::debug!("nothing listens to Spotify anymore");
    }
}
