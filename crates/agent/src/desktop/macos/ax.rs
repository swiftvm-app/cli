//! What macOS's accessibility, Core Foundation and Core Graphics say, called directly: the
//! few functions that reading and working a desktop takes, with the objects they return owned
//! and released, and nothing else of those frameworks.

#![allow(non_upper_case_globals, non_snake_case)]

use std::ffi::{c_char, c_void};

type Ref = *const c_void;

#[repr(C)]
struct Callbacks {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Rect {
    pub origin: Point,
    pub size: Size,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Range {
    location: isize,
    length: isize,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeArrayCallBacks: Callbacks;
    static kCFTypeDictionaryKeyCallBacks: Callbacks;
    static kCFTypeDictionaryValueCallBacks: Callbacks;
    static kCFBooleanTrue: Ref;
    fn CFRetain(value: Ref) -> Ref;
    fn CFRelease(value: Ref);
    fn CFGetTypeID(value: Ref) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFBooleanGetTypeID() -> usize;
    fn CFArrayGetTypeID() -> usize;
    fn CFArrayGetCount(array: Ref) -> isize;
    fn CFArrayGetValueAtIndex(array: Ref, index: isize) -> Ref;
    fn CFArrayCreate(allocator: Ref, values: *const Ref, count: isize, callbacks: *const Callbacks) -> Ref;
    fn CFDictionaryCreate(
        allocator: Ref,
        keys: *const Ref,
        values: *const Ref,
        count: isize,
        key_callbacks: *const Callbacks,
        value_callbacks: *const Callbacks,
    ) -> Ref;
    fn CFDictionaryGetValue(dictionary: Ref, key: Ref) -> Ref;
    fn CFStringCreateWithBytes(
        allocator: Ref,
        bytes: *const u8,
        length: isize,
        encoding: u32,
        external: u8,
    ) -> Ref;
    fn CFStringGetLength(string: Ref) -> isize;
    fn CFStringGetMaximumSizeForEncoding(length: isize, encoding: u32) -> isize;
    fn CFStringGetCString(string: Ref, buffer: *mut c_char, size: isize, encoding: u32) -> u8;
    fn CFNumberGetValue(number: Ref, kind: isize, value: *mut c_void) -> u8;
    fn CFNumberCreate(allocator: Ref, kind: isize, value: *const c_void) -> Ref;
    fn CFBooleanGetValue(boolean: Ref) -> u8;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: Ref) -> u8;
    fn AXUIElementCreateApplication(process: i32) -> Ref;
    fn AXUIElementCreateSystemWide() -> Ref;
    fn AXUIElementGetPid(element: Ref, process: *mut i32) -> i32;
    fn AXUIElementSetMessagingTimeout(element: Ref, seconds: f32) -> i32;
    fn AXUIElementCopyAttributeValue(element: Ref, attribute: Ref, value: *mut Ref) -> i32;
    fn AXUIElementCopyMultipleAttributeValues(
        element: Ref,
        attributes: Ref,
        options: u32,
        values: *mut Ref,
    ) -> i32;
    fn AXUIElementCopyActionNames(element: Ref, names: *mut Ref) -> i32;
    fn AXUIElementPerformAction(element: Ref, action: Ref) -> i32;
    fn AXUIElementSetAttributeValue(element: Ref, attribute: Ref, value: Ref) -> i32;
    fn AXUIElementIsAttributeSettable(element: Ref, attribute: Ref, settable: *mut u8) -> i32;
    fn AXValueGetTypeID() -> usize;
    fn AXValueGetType(value: Ref) -> u32;
    fn AXValueGetValue(value: Ref, kind: u32, result: *mut c_void) -> u8;
    fn AXValueCreate(kind: u32, value: *const c_void) -> Ref;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGMainDisplayID() -> u32;
    fn CGDisplayBounds(display: u32) -> Rect;
    fn CGWindowListCopyWindowInfo(options: u32, window: u32) -> Ref;
    fn CGPreflightScreenCaptureAccess() -> u8;
    fn CGRequestScreenCaptureAccess() -> u8;
    fn CGRectMakeWithDictionaryRepresentation(dictionary: Ref, rect: *mut Rect) -> u8;
}

const UTF8: u32 = 0x0800_0100;
// CFNumberType: kCFNumberSInt64Type and kCFNumberFloat64Type.
const SINT64: isize = 4;
const FLOAT64: isize = 6;
// AXValueType.
const POINT: u32 = 1;
const SIZE: u32 = 2;
const RANGE: u32 = 4;
const AX_ERROR: u32 = 5;

/// What an accessibility call says when it doesn't succeed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Failure(pub i32);

impl Failure {
    /// The part doesn't have the attribute, or has nothing in it.
    pub fn is_absent(self) -> bool {
        matches!(self.0, -25205 | -25212)
    }
}

/// An object of Core Foundation that this owns one reference to.
pub struct Object(Ref);

// Safety: the objects here are immutable values and accessibility elements, which the system
// lets any thread use.
unsafe impl Send for Object {}

impl Drop for Object {
    fn drop(&mut self) {
        // Safety: it owns the reference that it gives back.
        unsafe { CFRelease(self.0) }
    }
}

impl Object {
    /// Takes over a reference that a function that creates or copies has returned.
    fn owned(reference: Ref) -> Option<Self> {
        (!reference.is_null()).then_some(Self(reference))
    }

    /// Keeps a reference to something that another object holds on to.
    fn retained(reference: Ref) -> Option<Self> {
        // Safety: the reference is of an object that is alive.
        (!reference.is_null()).then(|| Self(unsafe { CFRetain(reference) }))
    }

    pub fn string(text: &str) -> Self {
        // Safety: the bytes are valid UTF-8, which the call copies.
        let made =
            unsafe { CFStringCreateWithBytes(std::ptr::null(), text.as_ptr(), text.len() as isize, UTF8, 0) };
        Self::owned(made).expect("a string can be made")
    }

    pub fn number(number: f64) -> Self {
        // Safety: the value is as large as the kind says.
        let made = unsafe { CFNumberCreate(std::ptr::null(), FLOAT64, (&raw const number).cast()) };
        Self::owned(made).expect("a number can be made")
    }

    pub fn truth() -> Self {
        // Safety: a constant, which this takes a reference to.
        Self::retained(unsafe { kCFBooleanTrue }).expect("true exists")
    }

    pub fn array(objects: &[&Object]) -> Self {
        let values: Vec<Ref> = objects.iter().map(|object| object.0).collect();
        // Safety: the array retains the values.
        let made = unsafe {
            CFArrayCreate(
                std::ptr::null(),
                values.as_ptr(),
                values.len() as isize,
                &raw const kCFTypeArrayCallBacks,
            )
        };
        Self::owned(made).expect("an array can be made")
    }

    pub fn dictionary(key: &Object, value: &Object) -> Self {
        // Safety: the dictionary retains what it is given.
        let made = unsafe {
            CFDictionaryCreate(
                std::ptr::null(),
                &key.0,
                &value.0,
                1,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            )
        };
        Self::owned(made).expect("a dictionary can be made")
    }

    fn is(&self, kind: unsafe extern "C" fn() -> usize) -> bool {
        // Safety: any object has a type.
        unsafe { CFGetTypeID(self.0) == kind() }
    }

    pub fn text(&self) -> Option<String> {
        if !self.is(CFStringGetTypeID) {
            return None;
        }
        // Safety: it is a string, and the buffer has the room that UTF-8 can take of it.
        unsafe {
            let size = CFStringGetMaximumSizeForEncoding(CFStringGetLength(self.0), UTF8) + 1;
            let mut buffer = vec![0u8; size as usize];
            if CFStringGetCString(self.0, buffer.as_mut_ptr().cast(), size, UTF8) == 0 {
                return None;
            }
            let end = buffer.iter().position(|&byte| byte == 0).unwrap_or(buffer.len());
            buffer.truncate(end);
            String::from_utf8(buffer).ok()
        }
    }

    pub fn float(&self) -> Option<f64> {
        if !self.is(CFNumberGetTypeID) {
            return None;
        }
        let mut number = 0f64;
        // Safety: it is a number, and the result has room for the kind that is asked for.
        (unsafe { CFNumberGetValue(self.0, FLOAT64, (&raw mut number).cast()) } != 0).then_some(number)
    }

    pub fn integer(&self) -> Option<i64> {
        if !self.is(CFNumberGetTypeID) {
            return None;
        }
        let mut number = 0i64;
        // Safety: as for `float`.
        (unsafe { CFNumberGetValue(self.0, SINT64, (&raw mut number).cast()) } != 0).then_some(number)
    }

    pub fn truthy(&self) -> Option<bool> {
        // Safety: it is a boolean when its type says so.
        self.is(CFBooleanGetTypeID)
            .then(|| unsafe { CFBooleanGetValue(self.0) } != 0)
    }

    /// What is in it, if it is an array.
    pub fn items(&self) -> Option<Vec<Object>> {
        if !self.is(CFArrayGetTypeID) {
            return None;
        }
        // Safety: indexes are within the count, and what is in an array stays while it does.
        unsafe {
            let count = CFArrayGetCount(self.0);
            Some(
                (0..count)
                    .filter_map(|index| Self::retained(CFArrayGetValueAtIndex(self.0, index)))
                    .collect(),
            )
        }
    }

    /// What the system puts in the place of an attribute that it couldn't read.
    pub fn failure(&self) -> Option<Failure> {
        self.wrapped::<i32>(AX_ERROR).map(Failure)
    }

    /// What it holds, if it is a value of accessibility of this kind, which `Value` is read as.
    fn wrapped<Value: Default>(&self, kind: u32) -> Option<Value> {
        // Safety: the value is read only if the type says that it is of accessibility's and of
        // this kind; `Value` is as large as the kind says.
        unsafe {
            if CFGetTypeID(self.0) != AXValueGetTypeID() || AXValueGetType(self.0) != kind {
                return None;
            }
            let mut result = Value::default();
            (AXValueGetValue(self.0, kind, (&raw mut result).cast()) != 0).then_some(result)
        }
    }

    pub fn point(&self) -> Option<Point> {
        self.wrapped(POINT)
    }

    pub fn size(&self) -> Option<Size> {
        self.wrapped(SIZE)
    }

    /// A range of text, as accessibility wraps one up.
    pub fn range(location: usize, length: usize) -> Self {
        let range = Range {
            location: location as isize,
            length: length as isize,
        };
        // Safety: the value is a range, which is what the kind says.
        Self::owned(unsafe { AXValueCreate(RANGE, (&raw const range).cast()) }).expect("a range can be made")
    }

    /// A dictionary's value for a key.
    fn entry(&self, key: &str) -> Option<Object> {
        let key = Self::string(key);
        // Safety: it is a dictionary where this is called, and the value is kept by it.
        Self::retained(unsafe { CFDictionaryGetValue(self.0, key.0) })
    }
}

// MARK: Accessibility

/// A part of a desktop that accessibility describes.
pub struct Element(Object);

fn check(code: i32) -> Result<(), Failure> {
    if code == 0 { Ok(()) } else { Err(Failure(code)) }
}

impl Element {
    pub fn application(process: i32) -> Self {
        // Safety: it makes an object for any process number.
        Self(Object::owned(unsafe { AXUIElementCreateApplication(process) }).expect("an element can be made"))
    }

    pub fn system_wide() -> Self {
        // Safety: as above.
        Self(Object::owned(unsafe { AXUIElementCreateSystemWide() }).expect("an element can be made"))
    }

    /// How long a call to the application may take before it counts as hung.
    pub fn patience(&self, seconds: f32) {
        // Safety: the element is one.
        unsafe { AXUIElementSetMessagingTimeout(self.0.0, seconds) };
    }

    pub fn process(&self) -> Option<i32> {
        let mut process = 0;
        // Safety: the element is one, and the process has room.
        (unsafe { AXUIElementGetPid(self.0.0, &mut process) } == 0).then_some(process)
    }

    pub fn attribute(&self, name: &str) -> Result<Object, Failure> {
        let name = Object::string(name);
        let mut value: Ref = std::ptr::null();
        // Safety: the element and the name are objects, and the value is a pointer to fill in.
        check(unsafe { AXUIElementCopyAttributeValue(self.0.0, name.0, &mut value) })?;
        Object::owned(value).ok_or(Failure(-25212))
    }

    /// Several attributes in one call. What can't be read is in the place of its value, as
    /// [`Object::failure`] says.
    pub fn attributes(&self, names: &[&str]) -> Result<Vec<Object>, Failure> {
        let names: Vec<Object> = names.iter().map(|name| Object::string(name)).collect();
        let list = Object::array(&names.iter().collect::<Vec<_>>());
        let mut values: Ref = std::ptr::null();
        // Safety: as for `attribute`; 0 asks for failures in the place of what isn't read.
        check(unsafe { AXUIElementCopyMultipleAttributeValues(self.0.0, list.0, 0, &mut values) })?;
        let values = Object::owned(values).ok_or(Failure(-25212))?;
        values.items().ok_or(Failure(-25212))
    }

    pub fn children(&self) -> Result<Vec<Element>, Failure> {
        Ok(Self::parts(self.attribute("AXChildren")?))
    }

    /// The elements that an attribute's value is made of.
    pub fn parts(value: Object) -> Vec<Element> {
        value
            .items()
            .unwrap_or_default()
            .into_iter()
            .map(Element)
            .collect()
    }

    /// An element that an attribute's value is, such as a window's application.
    pub fn from(value: Object) -> Element {
        Element(value)
    }

    pub fn actions(&self) -> Vec<String> {
        let mut names: Ref = std::ptr::null();
        // Safety: as for `attribute`.
        if unsafe { AXUIElementCopyActionNames(self.0.0, &mut names) } != 0 {
            return Vec::new();
        }
        Object::owned(names)
            .and_then(|names| names.items())
            .map(|names| names.iter().filter_map(Object::text).collect())
            .unwrap_or_default()
    }

    pub fn perform(&self, action: &str) -> Result<(), Failure> {
        let action = Object::string(action);
        // Safety: both are objects.
        check(unsafe { AXUIElementPerformAction(self.0.0, action.0) })
    }

    pub fn set(&self, attribute: &str, value: &Object) -> Result<(), Failure> {
        let attribute = Object::string(attribute);
        // Safety: all three are objects.
        check(unsafe { AXUIElementSetAttributeValue(self.0.0, attribute.0, value.0) })
    }

    pub fn is_settable(&self, attribute: &str) -> bool {
        let attribute = Object::string(attribute);
        let mut settable = 0u8;
        // Safety: as for `attribute`.
        unsafe { AXUIElementIsAttributeSettable(self.0.0, attribute.0, &mut settable) == 0 && settable != 0 }
    }
}

/// Whether this program may use accessibility, which the system asks the user for, in the
/// place that lists programs. With `prompt` it lists this program there, with a question.
pub fn is_trusted(prompt: bool) -> bool {
    if !prompt {
        return is_allowed();
    }
    let options = Object::dictionary(&Object::string("AXTrustedCheckOptionPrompt"), &Object::truth());
    // Safety: the options are a dictionary.
    unsafe { AXIsProcessTrustedWithOptions(options.0) != 0 }
}

/// Whether accessibility answers this program. `AXIsProcessTrusted` says what it found the
/// first time that it was asked, for as long as the process lives, so a grant that is given
/// after, or taken back, doesn't show in it. What accessibility does with a call is up to
/// date: of a program that isn't allowed it is told that the interface is disabled.
pub fn is_allowed() -> bool {
    // Any application with a window will do: the Dock has one.
    let Some(window) = windows()
        .into_iter()
        .find(|window| window.owner == "Dock")
        .or_else(|| windows().into_iter().next())
    else {
        // Safety: no arguments.
        return unsafe { AXIsProcessTrusted() } != 0;
    };
    let application = Element::application(window.process);
    application.patience(2.0);
    !matches!(application.attribute("AXRole"), Err(Failure(-25211)))
}

// MARK: Screen

/// The size of the main display in points.
pub fn display() -> [i64; 2] {
    // Safety: the main display exists, or has no size.
    let bounds = unsafe { CGDisplayBounds(CGMainDisplayID()) };
    [
        bounds.size.width.round() as i64,
        bounds.size.height.round() as i64,
    ]
}

/// Whether this program may read what is in other programs' windows. With `ask` it is listed
/// where the user allows that, with a question.
pub fn can_capture(ask: bool) -> bool {
    // Safety: no arguments.
    unsafe {
        if ask {
            CGRequestScreenCaptureAccess() != 0
        } else {
            CGPreflightScreenCaptureAccess() != 0
        }
    }
}

/// A window that is on the screen, as the system lists them: from the front to the back.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub process: i32,
    pub owner: String,
    pub layer: i64,
    pub bounds: Rect,
}

/// The windows on the screen. Where windows are is no secret to a program that isn't let see
/// what is in them.
pub fn windows() -> Vec<Window> {
    // On the screen only, and not the desktop's own.
    // Safety: the call makes a list, which this owns.
    let Some(list) = Object::owned(unsafe { CGWindowListCopyWindowInfo(1 | 16, 0) }) else {
        return Vec::new();
    };
    list.items()
        .unwrap_or_default()
        .iter()
        .filter_map(|window| {
            let bounds = window.entry("kCGWindowBounds")?;
            let mut rect = Rect::default();
            // Safety: it is a dictionary of a window's bounds.
            if unsafe { CGRectMakeWithDictionaryRepresentation(bounds.0, &mut rect) } == 0 {
                return None;
            }
            Some(Window {
                process: i32::try_from(window.entry("kCGWindowOwnerPID")?.integer()?).ok()?,
                owner: window
                    .entry("kCGWindowOwnerName")
                    .and_then(|name| name.text())
                    .unwrap_or_default(),
                layer: window.entry("kCGWindowLayer")?.integer()?,
                bounds: rect,
            })
        })
        .collect()
}
