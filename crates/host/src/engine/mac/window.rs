//! The runner's native window for macOS Setup Assistant and the installed desktop.

use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSApplicationTerminateReply,
    NSBackingStoreType, NSEventMask, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSDate, NSDefaultRunLoopMode, NSPoint, NSRect, NSSize};

use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Arc<AtomicBool>]
    struct ApplicationDelegate;

    unsafe impl NSObjectProtocol for ApplicationDelegate {}
    unsafe impl NSApplicationDelegate for ApplicationDelegate {
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _app: &NSApplication) -> NSApplicationTerminateReply {
            if !self.ivars().swap(true, Ordering::SeqCst) {
                crate::process::request_termination();
            }
            NSApplicationTerminateReply::TerminateLater
        }
    }
);

pub(super) struct Display {
    app: Retained<NSApplication>,
    delegate: Retained<ApplicationDelegate>,
    _window: Option<Retained<NSWindow>>,
}

impl Display {
    /// Opens the machine's native window when `visible`. Otherwise the process only has what
    /// reads the display and works the mouse and keyboard from outside ([`super::desk`]), which
    /// takes AppKit on the main thread all the same, as an application of no Dock icon or menu.
    pub fn open(machine: &VZVirtualMachine, title: &str, visible: bool) -> Result<Self> {
        let main = MainThreadMarker::new()
            .ok_or_else(|| failed("The macOS guest window requires the main thread."))?;
        let app = NSApplication::sharedApplication(main);
        let policy = if visible {
            NSApplicationActivationPolicy::Regular
        } else {
            NSApplicationActivationPolicy::Accessory
        };
        if !app.setActivationPolicy(policy) {
            return Err(failed("Could not show the guest window in this login session."));
        }
        let delegate = ApplicationDelegate::alloc(main).set_ivars(Arc::new(AtomicBool::new(false)));
        // Safety: the delegate inherits NSObject's initializer and Display retains it.
        let delegate: Retained<ApplicationDelegate> = unsafe { msg_send![super(delegate), init] };
        app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        app.finishLaunching();
        super::desk::open(machine)?;
        if !visible {
            return Ok(Self {
                app,
                delegate,
                _window: None,
            });
        }
        let bounds = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1024.0, 640.0));
        // Safety: AppKit owns the main-thread event handling. The view retains its VM,
        // while Display retains the window and releases it exactly once.
        unsafe {
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(main),
                bounds,
                NSWindowStyleMask::Titled | NSWindowStyleMask::Resizable | NSWindowStyleMask::Miniaturizable,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setReleasedWhenClosed(false);
            let view = VZVirtualMachineView::initWithFrame(VZVirtualMachineView::alloc(main), bounds);
            view.setVirtualMachine(Some(machine));
            view.setCapturesSystemKeys(true);
            view.setAutomaticallyReconfiguresDisplay(true);
            window.setTitle(&NSString::from_str(title));
            window.setContentView(Some(&view));
            window.makeFirstResponder(Some(&view));
            window.center();
            window.makeKeyAndOrderFront(None);
            app.activate();
            Ok(Self {
                app,
                delegate,
                _window: Some(window),
            })
        }
    }
}

impl super::super::Window for Display {
    fn quit_reply(&self) -> Box<dyn Fn(bool) + Send> {
        let pending = self.delegate.ivars().clone();
        Box::new(move |success| {
            let pending = pending.clone();
            DispatchQueue::main().exec_async(move || {
                if pending.swap(false, Ordering::SeqCst) {
                    let main = MainThreadMarker::new().expect("on the main queue");
                    NSApplication::sharedApplication(main).replyToApplicationShouldTerminate(success);
                }
            });
        })
    }

    fn pump(&self) {
        objc2::rc::autoreleasepool(|_| {
            let deadline = NSDate::distantPast();
            // Safety: this mode is a framework-owned immutable string.
            let mode = unsafe { NSDefaultRunLoopMode };
            while let Some(event) = self.app.nextEventMatchingMask_untilDate_inMode_dequeue(
                NSEventMask::Any,
                Some(&deadline),
                mode,
                true,
            ) {
                self.app.sendEvent(&event);
            }
            self.app.updateWindows();
        });
    }
}
