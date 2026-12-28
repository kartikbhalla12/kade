use crate::PlaybackChange;
use anyhow::{Context as _, Result};
use block2::RcBlock;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use objc2_app_kit::{
    NSRunningApplication, NSWorkspace, NSWorkspaceApplicationKey,
    NSWorkspaceDidLaunchApplicationNotification, NSWorkspaceDidTerminateApplicationNotification,
};
use objc2_core_foundation::{
    CFDictionary, CFNotificationCenter, CFNotificationName, CFNotificationSuspensionBehavior,
    CFString,
};
use objc2_foundation::{NSNotification, NSString};
use std::{ffi::c_void, ptr::NonNull};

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
    watch_app(sender);
    Ok(receiver)
}

/// Spotify itself doesn't tell when it opens, and not clearly when it quits.
fn watch_app(sender: &'static UnboundedSender<PlaybackChange>) {
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    // SAFETY: These are constants of the system.
    let changes = unsafe {
        [
            (
                NSWorkspaceDidLaunchApplicationNotification,
                PlaybackChange::Opened,
            ),
            (
                NSWorkspaceDidTerminateApplicationNotification,
                PlaybackChange::Closed,
            ),
        ]
    };
    for (name, change) in changes {
        let report = RcBlock::new(move |notification: NonNull<NSNotification>| {
            // SAFETY: The notification is valid during this call.
            if is_about_spotify(unsafe { notification.as_ref() }) {
                send(sender, change);
            }
        });
        // SAFETY: The block has the expected signature and only uses `sender`, which lives forever.
        // The observer is never removed, because Kade listens for as long as it runs.
        unsafe {
            center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &report);
        }
    }
    let app_id = NSString::from_str(APP_ID);
    if !NSRunningApplication::runningApplicationsWithBundleIdentifier(&app_id).is_empty() {
        send(sender, PlaybackChange::Opened);
    }
}

fn is_about_spotify(notification: &NSNotification) -> bool {
    // SAFETY: This is a constant of the system.
    let key = unsafe { NSWorkspaceApplicationKey };
    notification
        .userInfo()
        .and_then(|details| details.objectForKey(key))
        .and_then(|app| app.downcast::<NSRunningApplication>().ok())
        .and_then(|app| app.bundleIdentifier())
        .is_some_and(|app_id| app_id.to_string() == APP_ID)
}

fn send(sender: &UnboundedSender<PlaybackChange>, change: PlaybackChange) {
    if sender.unbounded_send(change).is_err() {
        log::debug!("nothing listens to Spotify anymore");
    }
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
    send(sender, change);
}
