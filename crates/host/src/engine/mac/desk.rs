//! A Mac guest's display, mouse and keyboard, as the Mac that runs it has them.
//!
//! The framework has one public way to a guest's display and its input devices: the view that
//! shows a machine to its user. This is such a view of its own, in a window that is never
//! shown. What it would show is read from the surface it shows it with, and what a user would do
//! over it with the mouse and the keyboard is handed to it as the events AppKit would make of
//! that.
//!
//! Nothing in the guest is asked and nothing there has to allow it: it works without the guest
//! tools, at a login screen, and while the guest's screen is locked.
//!
//! The view and the window are AppKit's, so they live on the process's main thread, in
//! [`STATE`]. Everything here that touches them runs there, called from the thread that
//! answers the machine's socket through [`on_main`].

use std::cell::RefCell;
use std::ffi::c_void;
use std::time::{Duration, Instant};

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{Encode, Encoding, MainThreadOnly, Message, RefEncode, class, msg_send};
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType, NSWindow};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use objc2_virtualization::{VZVirtualMachine, VZVirtualMachineView};
use proto::{Input, ScreenSize};

use super::super::Frame;
use crate::keymap::{self, Action, Button, Held};
use crate::{Error, ErrorCode, Result};

/// How long the guest gets to take in one key before the next.
const KEY_PAUSE: Duration = Duration::from_millis(4);
/// The same for the mouse, which a guest reads more into: a click is two events.
const MOUSE_PAUSE: Duration = Duration::from_millis(25);
/// How far one notch of the wheel scrolls, in the guest's points.
const POINTS_PER_NOTCH: i32 = 40;
/// How long a display that has no picture is waited for, the first time and after that.
const FIRST_PATIENCE: Duration = Duration::from_secs(3);
const PATIENCE: Duration = Duration::from_millis(300);
/// The size the view is shown at, whatever the guest's display has.
const VIEW: (f64, f64) = (1280.0, 800.0);

/// `BGRA`, the one way the framework lays a display's pixels out.
const BGRA: u32 = 0x4247_5241;

struct State {
    machine: Retained<VZVirtualMachine>,
    view: Retained<VZVirtualMachineView>,
    window: Retained<NSWindow>,
}

thread_local! {
    /// Set on the main thread, by [`open`].
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// What the keyboard and the pointer hold between requests, and whether the view has had the
/// time to be handed its first picture.
#[derive(Default)]
struct Holding {
    held: Held,
    settled: bool,
    /// Where the pointer is, in pixels of the display.
    at: (u32, u32),
    /// The button that is held down, which makes moving the pointer a drag.
    dragging: Option<Button>,
    /// The flags of the modifier keys that are held.
    flags: usize,
}

static HOLDING: std::sync::Mutex<Option<Holding>> = std::sync::Mutex::new(None);

fn failed(what: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::Engine, what.to_string())
}

#[repr(C)]
struct OpaqueEvent {
    _private: [u8; 0],
}

// Safety: CGEventRef is a pointer to a struct of this name.
unsafe impl RefEncode for OpaqueEvent {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("__CGEvent", &[]));
}

// Safety: the struct is opaque, with no fields.
unsafe impl Encode for OpaqueEvent {
    const ENCODING: Encoding = Encoding::Struct("__CGEvent", &[]);
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreateMouseEvent(
        source: *const c_void,
        kind: u32,
        position: NSPoint,
        button: u32,
    ) -> *mut OpaqueEvent;
    fn CGEventCreateScrollWheelEvent2(
        source: *const c_void,
        units: u32,
        wheel_count: u32,
        wheel1: i32,
        wheel2: i32,
        wheel3: i32,
    ) -> *mut OpaqueEvent;
    fn CGEventSetLocation(event: *mut OpaqueEvent, position: NSPoint);
    fn CGMainDisplayID() -> u32;
    fn CGDisplayBounds(display: u32) -> NSRect;
    fn CGSessionCopyCurrentDictionary() -> *const c_void;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *const c_void);
    fn CFGetTypeID(object: *const c_void) -> usize;
}

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceGetTypeID() -> usize;
    fn IOSurfaceGetWidth(surface: *const c_void) -> usize;
    fn IOSurfaceGetHeight(surface: *const c_void) -> usize;
    fn IOSurfaceGetPixelFormat(surface: *const c_void) -> u32;
    fn IOSurfaceGetBytesPerRow(surface: *const c_void) -> usize;
    fn IOSurfaceGetBaseAddress(surface: *const c_void) -> *const u8;
    fn IOSurfaceGetSeed(surface: *const c_void) -> u32;
    fn IOSurfaceLock(surface: *const c_void, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceUnlock(surface: *const c_void, options: u32, seed: *mut u32) -> i32;
}

/// Whether the view was made, which it isn't without a login session. Kept apart from what is
/// held: input takes that out for as long as it sends its events, and a picture asked for in
/// the meantime has a view all the same.
static OPENED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) fn is_open() -> bool {
    OPENED.load(std::sync::atomic::Ordering::SeqCst)
}

/// Whether this process has a login session on this Mac's screen, which AppKit needs.
pub(super) fn has_session() -> bool {
    // Safety: a call without arguments. What it returns is released.
    unsafe {
        let session = CGSessionCopyCurrentDictionary();
        if session.is_null() {
            return false;
        }
        CFRelease(session);
        true
    }
}

/// Runs `work` on the main thread, which the caller isn't, and returns what it returned.
fn on_main<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    let mut result = None;
    DispatchQueue::main().exec_sync(|| result = Some(work()));
    result.expect("the main queue ran the work")
}

/// Makes the view of `machine` in a window that is never shown. On the main thread.
pub(super) fn open(machine: &VZVirtualMachine) -> Result<()> {
    let main =
        objc2::MainThreadMarker::new().ok_or_else(|| failed("The macOS display needs the main thread."))?;
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(VIEW.0, VIEW.1));
    // Safety: AppKit objects on the main thread. The view keeps its machine, and the state keeps
    // the view and the window for as long as the process lives.
    unsafe {
        let window = objc2_app_kit::NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(main),
            frame,
            objc2_app_kit::NSWindowStyleMask::Borderless,
            objc2_app_kit::NSBackingStoreType::Buffered,
            false,
        );
        window.setReleasedWhenClosed(false);
        let view = VZVirtualMachineView::initWithFrame(VZVirtualMachineView::alloc(main), frame);
        // The display keeps the size its user gave it. This view only looks on.
        view.setAutomaticallyReconfiguresDisplay(false);
        view.setVirtualMachine(Some(machine));
        let content: Option<Retained<AnyObject>> = msg_send![&*window, contentView];
        if let Some(content) = content {
            let _: () = msg_send![&*content, addSubview: &*view];
        }
        STATE.with(|state| {
            *state.borrow_mut() = Some(State {
                machine: machine.retain(),
                view,
                window,
            });
        });
    }
    *HOLDING.lock().unwrap() = Some(Holding::default());
    OPENED.store(true, std::sync::atomic::Ordering::SeqCst);
    Ok(())
}

/// The surface that the view shows the display with, if it has one. The view is the framework's
/// own, and how it shows a display is its business: it gives one of its layers a surface for its
/// contents, so that is what is looked for.
fn surface(view: &VZVirtualMachineView) -> Option<*const c_void> {
    // Safety: plain messages to a layer tree that lives through the call.
    unsafe {
        let layer: Option<Retained<AnyObject>> = msg_send![view, layer];
        find_surface(&*layer?)
    }
}

unsafe fn find_surface(layer: &AnyObject) -> Option<*const c_void> {
    unsafe {
        let contents: Option<Retained<AnyObject>> = msg_send![layer, contents];
        if let Some(contents) = contents {
            let pointer = Retained::as_ptr(&contents).cast::<c_void>();
            if CFGetTypeID(pointer) == IOSurfaceGetTypeID() {
                return Some(pointer);
            }
        }
        let sublayers: Option<Retained<objc2_foundation::NSArray<AnyObject>>> = msg_send![layer, sublayers];
        for sublayer in sublayers?.iter() {
            if let Some(found) = find_surface(&sublayer) {
                return Some(found);
            }
        }
        None
    }
}

/// One picture of the display, copied out of the surface that held it. On the main thread.
fn copy() -> Option<(u32, u32, Vec<u8>)> {
    STATE.with(|state| {
        let state = state.borrow();
        let state = state.as_ref()?;
        let surface = surface(&state.view)?;
        // Safety: the surface is held by the layer, which lives through this call on the thread
        // that owns it. The guest draws into it while it is read: a picture that changed
        // meanwhile is read again.
        unsafe {
            let (width, height) = (IOSurfaceGetWidth(surface), IOSurfaceGetHeight(surface));
            if IOSurfaceGetPixelFormat(surface) != BGRA || width == 0 || height == 0 {
                return None;
            }
            let stride = IOSurfaceGetBytesPerRow(surface);
            let mut rgb = vec![0u8; width * height * 3];
            for _ in 0..3 {
                let seed = IOSurfaceGetSeed(surface);
                // Read only, which is option 1.
                IOSurfaceLock(surface, 1, std::ptr::null_mut());
                let base = IOSurfaceGetBaseAddress(surface);
                for row in 0..height {
                    let line = std::slice::from_raw_parts(base.add(row * stride), width * 4);
                    let out = &mut rgb[row * width * 3..(row + 1) * width * 3];
                    for (pixel, rgb) in line.as_chunks::<4>().0.iter().zip(out.as_chunks_mut::<3>().0) {
                        *rgb = [pixel[2], pixel[1], pixel[0]];
                    }
                }
                IOSurfaceUnlock(surface, 1, std::ptr::null_mut());
                if IOSurfaceGetSeed(surface) == seed {
                    break;
                }
            }
            Some((width as u32, height as u32, rgb))
        }
    })
}

/// The size the display has, which it still has when it is off and shows nothing. On the main
/// thread.
fn configured_size() -> Option<(u32, u32)> {
    STATE.with(|state| {
        let state = state.borrow();
        let state = state.as_ref()?;
        // Safety: plain messages to objects that live through the call.
        unsafe {
            let devices: Retained<objc2_foundation::NSArray<AnyObject>> =
                msg_send![&*state.machine, graphicsDevices];
            let device = devices.firstObject()?;
            let displays: Retained<objc2_foundation::NSArray<AnyObject>> = msg_send![&*device, displays];
            let display = displays.firstObject()?;
            let size: NSSize = msg_send![&*display, sizeInPixels];
            (size.width >= 1.0 && size.height >= 1.0).then_some((size.width as u32, size.height as u32))
        }
    })
}

/// The display as it is now, waiting for the guest to show one if it hasn't yet.
pub(super) fn frame(scale: f64) -> Result<Frame> {
    let first = !HOLDING
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|holding| holding.settled);
    let patience = if first { FIRST_PATIENCE } else { PATIENCE };
    let deadline = Instant::now() + patience;
    loop {
        if let Some((width, height, rgb)) = on_main(copy) {
            if let Some(holding) = HOLDING.lock().unwrap().as_mut() {
                holding.settled = true;
            }
            return Ok(Frame {
                size: ScreenSize {
                    scale,
                    ..ScreenSize::pixels(width, height)
                },
                rgb,
            });
        }
        if Instant::now() >= deadline {
            if let Some(holding) = HOLDING.lock().unwrap().as_mut() {
                holding.settled = true;
            }
            // A display that the guest turned off shows nothing until a key wakes it.
            input_events(&[
                Input::Key {
                    keysym: 0xffe1,
                    down: true,
                },
                Input::Key {
                    keysym: 0xffe1,
                    down: false,
                },
            ])?;
            return wait_for_frame(scale, Duration::from_secs(4));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_for_frame(scale: f64, patience: Duration) -> Result<Frame> {
    let deadline = Instant::now() + patience;
    loop {
        if let Some((width, height, rgb)) = on_main(copy) {
            return Ok(Frame {
                size: ScreenSize {
                    scale,
                    ..ScreenSize::pixels(width, height)
                },
                rgb,
            });
        }
        if Instant::now() >= deadline {
            return Err(Error::new(
                ErrorCode::Guest,
                "The guest's display shows nothing. It may be starting, or asleep.",
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Presses keys and moves the pointer, and says how large the display is.
pub(super) fn input(events: &[Input], scale: f64) -> Result<ScreenSize> {
    keymap::typeable(events)?;
    let size = input_events(events)?;
    Ok(ScreenSize {
        scale,
        ..ScreenSize::pixels(size.0, size.1)
    })
}

fn input_events(events: &[Input]) -> Result<(u32, u32)> {
    // What is asked of the keyboard and the pointer is done one request at a time: two at once
    // would press each other's keys.
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _turn = TURN.lock().unwrap();
    let first = !HOLDING
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|holding| holding.settled);
    // A view that was only just made isn't listened to yet.
    let size = match on_main(|| copy().map(|(width, height, _)| (width, height))) {
        Some(size) => size,
        None => {
            if first {
                std::thread::sleep(Duration::from_secs(2));
            }
            match on_main(|| copy().map(|(width, height, _)| (width, height))) {
                Some(size) => size,
                None => on_main(configured_size)
                    .ok_or_else(|| Error::new(ErrorCode::Guest, "The guest's display isn't there yet."))?,
            }
        }
    };
    if let Some(holding) = HOLDING.lock().unwrap().as_mut() {
        holding.settled = true;
    }
    let mut holding = HOLDING.lock().unwrap().take().unwrap_or_default();
    let actions = keymap::translate(events, &mut holding.held);
    let result = (|| {
        for action in actions {
            match action {
                Action::Pause { milliseconds } => {
                    std::thread::sleep(Duration::from_millis(u64::from(milliseconds.min(10_000))));
                }
                Action::Move { x, y } => {
                    if x >= size.0 || y >= size.1 {
                        return Err(Error::new(
                            ErrorCode::InvalidArgument,
                            format!(
                                "{x}, {y} is off the screen, which is {}x{}: places go from 0, 0 at its top left.",
                                size.0, size.1
                            ),
                        ));
                    }
                    holding.at = (x, y);
                    let button = holding.dragging;
                    mouse(Mouse::Moved, button, holding.at, size)?;
                }
                Action::Button { button, down } => {
                    holding.dragging = down.then_some(button);
                    mouse(
                        if down { Mouse::Down } else { Mouse::Up },
                        Some(button),
                        holding.at,
                        size,
                    )?;
                }
                Action::Wheel { x, y } => wheel(x, y, holding.at, size)?,
                Action::Key { keysym, down } => key(keysym, down, &mut holding)?,
            }
        }
        Ok(())
    })();
    *HOLDING.lock().unwrap() = Some(holding);
    result.map(|()| size)
}

#[derive(Clone, Copy, PartialEq)]
enum Mouse {
    Moved,
    Down,
    Up,
}

/// Where a pixel of the display is in the view's window: its middle, in the view's own points,
/// which count upwards.
fn place(pixel: (u32, u32), size: (u32, u32)) -> NSPoint {
    let in_view = NSPoint::new(
        (f64::from(pixel.0) + 0.5) / f64::from(size.0) * VIEW.0,
        (1.0 - (f64::from(pixel.1) + 0.5) / f64::from(size.1)) * VIEW.1,
    );
    STATE.with(|state| {
        let state = state.borrow();
        match state.as_ref() {
            Some(state) => {
                // Safety: a plain message to the view.
                unsafe {
                    msg_send![&*state.view, convertPoint: in_view, toView: std::ptr::null::<AnyObject>()]
                }
            }
            None => in_view,
        }
    })
}

fn window_number() -> isize {
    STATE.with(|state| {
        state.borrow().as_ref().map_or(0, |state| {
            // Safety: a plain message to the window.
            unsafe { msg_send![&*state.window, windowNumber] }
        })
    })
}

fn uptime() -> f64 {
    objc2_foundation::NSProcessInfo::processInfo().systemUptime()
}

/// Hands the view what a mouse did at a pixel, which the main thread does, and waits for the
/// guest to take it in.
///
/// `button` is the one that does it, or the one that is held down while the pointer moves.
fn mouse(kind: Mouse, button: Option<Button>, pixel: (u32, u32), size: (u32, u32)) -> Result<()> {
    let held_down = kind == Mouse::Moved && button.is_some();
    let button = button.unwrap_or(Button::Left);
    let done = on_main(|| {
        let at = place(pixel, size);
        STATE.with(|state| {
            let state = state.borrow();
            let state = state.as_ref()?;
            let event: Option<Retained<NSEvent>> = if button == Button::Left {
                let kind = match (kind, held_down) {
                    (Mouse::Moved, false) => NSEventType::MouseMoved,
                    (Mouse::Moved, true) => NSEventType::LeftMouseDragged,
                    (Mouse::Down, _) => NSEventType::LeftMouseDown,
                    (Mouse::Up, _) => NSEventType::LeftMouseUp,
                };
                let pressed = matches!(kind, NSEventType::LeftMouseDown | NSEventType::LeftMouseDragged);
                // Safety: a class method with plain arguments.
                unsafe {
                    msg_send![
                        class!(NSEvent),
                        mouseEventWithType: kind,
                        location: at,
                        modifierFlags: NSEventModifierFlags::empty(),
                        timestamp: uptime(),
                        windowNumber: window_number(),
                        context: std::ptr::null::<AnyObject>(),
                        eventNumber: 0isize,
                        clickCount: isize::from(kind != NSEventType::MouseMoved),
                        pressure: if pressed { 1.0f32 } else { 0.0 }
                    ]
                }
            } else {
                // AppKit makes every event it is asked for with the first button. Core Graphics
                // is told which.
                let right = button == Button::Right;
                let kind = match (kind, held_down) {
                    (Mouse::Down, _) => 3 + u32::from(!right) * 22,
                    (Mouse::Up, _) => 4 + u32::from(!right) * 22,
                    (Mouse::Moved, _) => 7 + u32::from(!right) * 20,
                };
                let _ = held_down;
                core_graphics_event(at, |position| unsafe {
                    CGEventCreateMouseEvent(std::ptr::null(), kind, position, if right { 1 } else { 2 })
                })
            };
            let event = event?;
            let view = &*state.view;
            // Safety: plain messages to the view with an event it takes.
            unsafe {
                match (event.r#type(), button) {
                    (NSEventType::MouseMoved, _) => msg_send![view, mouseMoved: &*event],
                    (NSEventType::LeftMouseDown, _) => msg_send![view, mouseDown: &*event],
                    (NSEventType::LeftMouseUp, _) => msg_send![view, mouseUp: &*event],
                    (NSEventType::LeftMouseDragged, _) => msg_send![view, mouseDragged: &*event],
                    (NSEventType::RightMouseDown, _) => msg_send![view, rightMouseDown: &*event],
                    (NSEventType::RightMouseUp, _) => msg_send![view, rightMouseUp: &*event],
                    (NSEventType::RightMouseDragged, _) => msg_send![view, rightMouseDragged: &*event],
                    (NSEventType::OtherMouseDown, _) => msg_send![view, otherMouseDown: &*event],
                    (NSEventType::OtherMouseUp, _) => msg_send![view, otherMouseUp: &*event],
                    (NSEventType::OtherMouseDragged, _) => msg_send![view, otherMouseDragged: &*event],
                    _ => return None,
                }
            }
            Some(())
        })
    });
    if done.is_none() {
        return Err(failed("The macOS display couldn't take a mouse event."));
    }
    std::thread::sleep(MOUSE_PAUSE);
    Ok(())
}

/// An event of the kind only Core Graphics makes, at `at` in the view's window.
///
/// Such an event belongs to no window, so AppKit says where on the screen it happened, and the
/// view takes that for a place in its window. It is made where the two are the same number.
fn core_graphics_event(
    at: NSPoint,
    make: impl FnOnce(NSPoint) -> *mut OpaqueEvent,
) -> Option<Retained<NSEvent>> {
    // Core Graphics counts down from the top of the first display, AppKit up from its bottom.
    // Safety: plain calls; the event is released once AppKit has made its own.
    unsafe {
        let height = CGDisplayBounds(CGMainDisplayID()).size.height;
        let on_screen = NSPoint::new(at.x, height - at.y);
        let made = make(on_screen);
        if made.is_null() {
            return None;
        }
        CGEventSetLocation(made, on_screen);
        let event: Option<Retained<NSEvent>> = msg_send![class!(NSEvent), eventWithCGEvent: made];
        CFRelease(made.cast());
        let event = event?;
        let location: NSPoint = msg_send![&*event, locationInWindow];
        ((location.x - at.x).abs() < 1.0 && (location.y - at.y).abs() < 1.0).then_some(event)
    }
}

/// Turns the wheel by so many notches, each a stretch of the guest's points.
fn wheel(x: i32, y: i32, pixel: (u32, u32), size: (u32, u32)) -> Result<()> {
    let done = on_main(|| {
        let at = place(pixel, size);
        let event = core_graphics_event(at, |_| unsafe {
            // Up is positive for a wheel, and so is left.
            CGEventCreateScrollWheelEvent2(
                std::ptr::null(),
                0,
                2,
                -y * POINTS_PER_NOTCH,
                -x * POINTS_PER_NOTCH,
                0,
            )
        })?;
        STATE.with(|state| {
            let state = state.borrow();
            let state = state.as_ref()?;
            // Safety: a plain message to the view with an event it takes.
            unsafe {
                let _: () = msg_send![&*state.view, scrollWheel: &*event];
            }
            Some(())
        })
    });
    if done.is_none() {
        return Err(failed("The macOS display couldn't take a turn of the wheel."));
    }
    std::thread::sleep(MOUSE_PAUSE);
    Ok(())
}

/// What every key event says of the keys that are held, when none is.
const NO_MODIFIERS: usize = 0x100;

/// Hands the view a key going down or coming up. The view goes by the key's number: which
/// character that makes is the guest's business.
fn key(keysym: u32, down: bool, holding: &mut Holding) -> Result<()> {
    let code = keymap::mac_key(keysym).ok_or_else(|| failed("A key has no number on a Mac."))?;
    // What a held key adds to the flags: its kind, and that it is the one on the left of the
    // keyboard. The view goes by the second, as it has to for a guest that tells the two apart.
    let modifier = match keysym {
        0xffeb => Some((1usize << 20, 0x8usize)),
        0xffe1 => Some((1 << 17, 0x2)),
        0xffe9 | 0xfe03 => Some((1 << 19, 0x20)),
        0xffe3 => Some((1 << 18, 0x1)),
        _ => None,
    };
    let flags = holding.modifiers(modifier.filter(|_| down), modifier.filter(|_| !down));
    let kind = match (modifier.is_some(), down) {
        (true, _) => NSEventType::FlagsChanged,
        (false, true) => NSEventType::KeyDown,
        (false, false) => NSEventType::KeyUp,
    };
    let done = on_main(|| {
        STATE.with(|state| {
            let state = state.borrow();
            let state = state.as_ref()?;
            let empty = NSString::from_str("");
            // Safety: a class method with plain arguments, and messages to the view.
            unsafe {
                let event: Option<Retained<NSEvent>> = msg_send![
                    class!(NSEvent),
                    keyEventWithType: kind,
                    location: NSPoint::new(0.0, 0.0),
                    modifierFlags: NSEventModifierFlags(flags),
                    timestamp: uptime(),
                    windowNumber: window_number(),
                    context: std::ptr::null::<AnyObject>(),
                    characters: &*empty,
                    charactersIgnoringModifiers: &*empty,
                    isARepeat: false,
                    keyCode: code
                ];
                let event = event?;
                let view = &*state.view;
                match kind {
                    NSEventType::KeyDown => msg_send![view, keyDown: &*event],
                    NSEventType::KeyUp => msg_send![view, keyUp: &*event],
                    _ => msg_send![view, flagsChanged: &*event],
                }
            }
            Some(())
        })
    });
    if done.is_none() {
        return Err(failed("The macOS display couldn't take a key."));
    }
    std::thread::sleep(KEY_PAUSE);
    Ok(())
}

impl Holding {
    /// The flags that every key event carries while the modifiers held are held: the one that
    /// goes down is added first, and the one that comes up is taken away.
    fn modifiers(&mut self, adds: Option<(usize, usize)>, removes: Option<(usize, usize)>) -> usize {
        if let Some((kind, side)) = adds {
            self.flags |= kind | side;
        }
        if let Some((kind, side)) = removes {
            self.flags &= !(kind | side);
        }
        NO_MODIFIERS | self.flags
    }
}
