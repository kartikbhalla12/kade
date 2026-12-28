use super::WebPlayerEvent;
use anyhow::{Context as _, Result};
use futures::channel::mpsc::UnboundedSender;
use objc2::{
    DefinedClass as _, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained,
    runtime::ProtocolObject, sel,
};
use objc2_app_kit::{NSBackingStoreType, NSWindow, NSWindowStyleMask};
use objc2_foundation::{NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSURL};
use objc2_web_kit::{
    WKAudiovisualMediaTypes, WKInactiveSchedulingPolicy, WKScriptMessage, WKScriptMessageHandler,
    WKUserContentController, WKUserScript, WKUserScriptInjectionTime, WKWebView,
    WKWebViewConfiguration, WKWebsiteDataStore,
};

const PAGE: &str = include_str!("web_player.html");
const MEDIA_KEYS: &str = include_str!("media_keys.js");
/// Spotify's player only starts on a page with an encrypted address. Nothing is loaded from it.
const PAGE_ORIGIN: &str = "https://kade-spotify.localhost/";
const HANDLER_NAME: &str = "kade";

pub(super) struct Page {
    view: Retained<WKWebView>,
    /// Never shown, but a page needs one.
    window: Retained<NSWindow>,
}

impl Page {
    pub(super) fn open(events: UnboundedSender<WebPlayerEvent>) -> Result<Self> {
        let main_thread = MainThreadMarker::new().context("not on the main thread")?;
        let address = NSURL::URLWithString(&NSString::from_str(PAGE_ORIGIN))
            .context("the address of the player is not valid")?;
        let frame = NSRect::new(NSPoint::new(0., 0.), NSSize::new(200., 200.));

        // SAFETY: This is the main thread, and the window is not released when it is closed,
        // because `Retained` does that.
        unsafe {
            let configuration = WKWebViewConfiguration::new(main_thread);
            configuration
                .setMediaTypesRequiringUserActionForPlayback(WKAudiovisualMediaTypes::None);
            configuration
                .setWebsiteDataStore(&WKWebsiteDataStore::nonPersistentDataStore(main_thread));
            configuration
                .userContentController()
                .addScriptMessageHandler_name(
                    ProtocolObject::from_ref(&*MessageHandler::new(events, main_thread)),
                    &NSString::from_str(HANDLER_NAME),
                );
            configuration.userContentController().addUserScript(
                &WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
                    WKUserScript::alloc(main_thread),
                    &NSString::from_str(MEDIA_KEYS),
                    WKUserScriptInjectionTime::AtDocumentStart,
                    false,
                ),
            );
            // Otherwise macOS puts the page to sleep after a few seconds, because it is hidden, and
            // the music stops. Older versions than macOS 14 don't have this.
            let preferences = configuration.preferences();
            if preferences.respondsToSelector(sel!(setInactiveSchedulingPolicy:)) {
                preferences.setInactiveSchedulingPolicy(WKInactiveSchedulingPolicy::None);
            }

            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(main_thread),
                frame,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setReleasedWhenClosed(false);
            let view = WKWebView::initWithFrame_configuration(
                WKWebView::alloc(main_thread),
                frame,
                &configuration,
            );
            window
                .contentView()
                .context("the window of the player has no content")?
                .addSubview(&view);
            view.loadHTMLString_baseURL(&NSString::from_str(PAGE), Some(&address));
            Ok(Self { view, window })
        }
    }

    pub(super) fn run_script(&self, script: String) {
        // SAFETY: The page is only used on the main thread, here and below.
        unsafe {
            self.view
                .evaluateJavaScript_completionHandler(&NSString::from_str(&script), None);
        }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        unsafe {
            self.view
                .configuration()
                .userContentController()
                .removeAllScriptMessageHandlers();
            self.view.stopLoading();
        }
        self.view.removeFromSuperview();
        self.window.close();
    }
}

define_class!(
    // SAFETY: `NSObject` has no requirements for subclasses, and this doesn't implement `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = UnboundedSender<WebPlayerEvent>]
    struct MessageHandler;

    // SAFETY: `NSObjectProtocol` has no requirements.
    unsafe impl NSObjectProtocol for MessageHandler {}

    // SAFETY: The signature is the one of the protocol.
    unsafe impl WKScriptMessageHandler for MessageHandler {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        unsafe fn did_receive(&self, _: &WKUserContentController, message: &WKScriptMessage) {
            let Ok(message) = unsafe { message.body() }.downcast::<NSString>() else {
                log::warn!("Unknown message of the Spotify player");
                return;
            };
            match serde_json::from_str::<WebPlayerEvent>(&message.to_string()) {
                Ok(event) => {
                    if self.ivars().unbounded_send(event).is_err() {
                        log::debug!("nothing listens to the Spotify player anymore");
                    }
                }
                Err(error) => log::warn!("Unknown message of the Spotify player: {error}"),
            }
        }
    }
);

impl MessageHandler {
    fn new(
        events: UnboundedSender<WebPlayerEvent>,
        main_thread: MainThreadMarker,
    ) -> Retained<Self> {
        let this = Self::alloc(main_thread).set_ivars(events);
        // SAFETY: `init` of `NSObject` has this signature.
        unsafe { msg_send![super(this), init] }
    }
}
