use std::ffi::{c_char, c_void, CString};
use std::ptr;

use chordis_bridge_core::{Config, ImeSnapshot, MacosInputSourceProps};

use crate::ime::ImeTrigger;
use crate::transport::macos::cf_string_to_rust;

type CFIndex = isize;
type CFTypeID = usize;
type CFAllocatorRef = *const c_void;
type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFBooleanRef = *const c_void;
type CFArrayRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFNotificationCenterRef = *mut c_void;
type TISInputSourceRef = *mut c_void;

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_CF_NOTIFICATION_SUSPENSION_BEHAVIOR_DELIVER_IMMEDIATELY: CFIndex = 4;

type CFNotificationCallback = extern "C" fn(
    center: CFNotificationCenterRef,
    observer: *mut c_void,
    name: CFStringRef,
    object: *const c_void,
    user_info: CFDictionaryRef,
);

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFAllocatorDefault: CFAllocatorRef;

    fn CFRelease(cf: CFTypeRef);
    fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
    fn CFStringGetTypeID() -> CFTypeID;
    fn CFBooleanGetTypeID() -> CFTypeID;
    fn CFArrayGetTypeID() -> CFTypeID;

    fn CFBooleanGetValue(boolean: CFBooleanRef) -> u8;
    fn CFArrayGetCount(the_array: CFArrayRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: CFIndex) -> *const c_void;

    fn CFStringCreateWithCString(
        alloc: CFAllocatorRef,
        c_str: *const c_char,
        encoding: u32,
    ) -> CFStringRef;

    fn CFNotificationCenterGetDistributedCenter() -> CFNotificationCenterRef;
    fn CFNotificationCenterAddObserver(
        center: CFNotificationCenterRef,
        observer: *const c_void,
        call_back: CFNotificationCallback,
        name: CFStringRef,
        object: *const c_void,
        suspension_behavior: CFIndex,
    );
    fn CFNotificationCenterRemoveEveryObserver(
        center: CFNotificationCenterRef,
        observer: *const c_void,
    );
}

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    static kTISPropertyInputSourceID: CFStringRef;
    static kTISPropertyLocalizedName: CFStringRef;
    static kTISPropertyInputSourceIsASCIICapable: CFStringRef;
    static kTISPropertyInputSourceLanguages: CFStringRef;
    static kTISNotifySelectedKeyboardInputSourceChanged: CFStringRef;

    fn TISCopyCurrentKeyboardInputSource() -> TISInputSourceRef;
    fn TISGetInputSourceProperty(source: TISInputSourceRef, property_key: CFStringRef) -> *const c_void;
}

/// Query the currently selected macOS keyboard input source on the main thread.
pub fn current_input_source(config: &Config) -> Option<ImeSnapshot> {
    let props = current_input_source_props()?;
    Some(ImeSnapshot::from_macos(&props, config))
}

pub fn current_input_source_props() -> Option<MacosInputSourceProps> {
    unsafe {
        let source = TISCopyCurrentKeyboardInputSource();
        if source.is_null() {
            return None;
        }

        let id = get_string_prop(source, kTISPropertyInputSourceID).unwrap_or_default();
        let localized_name = get_string_prop(source, kTISPropertyLocalizedName);
        let is_ascii_capable = get_bool_prop(source, kTISPropertyInputSourceIsASCIICapable)
            .unwrap_or(false);
        let languages = get_string_array_prop(source, kTISPropertyInputSourceLanguages);

        CFRelease(source as CFTypeRef);

        Some(MacosInputSourceProps {
            id,
            localized_name,
            is_ascii_capable,
            languages,
        })
    }
}

unsafe fn get_string_prop(source: TISInputSourceRef, key: CFStringRef) -> Option<String> {
    let val = TISGetInputSourceProperty(source, key);
    if val.is_null() || CFGetTypeID(val) != CFStringGetTypeID() {
        return None;
    }
    cf_string_to_rust(val)
}

unsafe fn get_bool_prop(source: TISInputSourceRef, key: CFStringRef) -> Option<bool> {
    let val = TISGetInputSourceProperty(source, key);
    if val.is_null() || CFGetTypeID(val) != CFBooleanGetTypeID() {
        return None;
    }
    Some(CFBooleanGetValue(val) != 0)
}

unsafe fn get_string_array_prop(source: TISInputSourceRef, key: CFStringRef) -> Vec<String> {
    let val = TISGetInputSourceProperty(source, key);
    if val.is_null() || CFGetTypeID(val) != CFArrayGetTypeID() {
        return Vec::new();
    }
    let count = CFArrayGetCount(val);
    let mut out = Vec::with_capacity(count.max(0) as usize);
    for idx in 0..count {
        let item = CFArrayGetValueAtIndex(val, idx);
        if !item.is_null() && CFGetTypeID(item) == CFStringGetTypeID() {
            if let Some(s) = cf_string_to_rust(item) {
                out.push(s);
            }
        }
    }
    out
}

struct ObserverBox {
    callback: Box<dyn Fn(ImeTrigger)>,
}

/// Registers distributed notifications on the main `CFRunLoop`:
/// - `kTISNotifySelectedKeyboardInputSourceChanged` (differential sync)
/// - `com.apple.screenIsUnlocked` (unconditional resync)
pub struct DistributedImeObserver {
    raw_box: *mut ObserverBox,
}

impl DistributedImeObserver {
    pub fn start<F>(callback: F) -> Self
    where
        F: Fn(ImeTrigger) + 'static,
    {
        let boxed = Box::new(ObserverBox {
            callback: Box::new(callback),
        });
        let raw_box = Box::into_raw(boxed);

        unsafe {
            let center = CFNotificationCenterGetDistributedCenter();
            CFNotificationCenterAddObserver(
                center,
                raw_box.cast::<c_void>(),
                on_tis_changed,
                kTISNotifySelectedKeyboardInputSourceChanged,
                ptr::null(),
                K_CF_NOTIFICATION_SUSPENSION_BEHAVIOR_DELIVER_IMMEDIATELY,
            );

            let unlock_c = CString::new("com.apple.screenIsUnlocked").unwrap();
            let unlock_name = CFStringCreateWithCString(
                kCFAllocatorDefault,
                unlock_c.as_ptr(),
                K_CF_STRING_ENCODING_UTF8,
            );
            if !unlock_name.is_null() {
                CFNotificationCenterAddObserver(
                    center,
                    raw_box.cast::<c_void>(),
                    on_screen_unlocked,
                    unlock_name,
                    ptr::null(),
                    K_CF_NOTIFICATION_SUSPENSION_BEHAVIOR_DELIVER_IMMEDIATELY,
                );
                CFRelease(unlock_name);
            }
        }

        Self { raw_box }
    }
}

impl Drop for DistributedImeObserver {
    fn drop(&mut self) {
        unsafe {
            let center = CFNotificationCenterGetDistributedCenter();
            CFNotificationCenterRemoveEveryObserver(center, self.raw_box.cast::<c_void>());
            drop(Box::from_raw(self.raw_box));
        }
    }
}

extern "C" fn on_tis_changed(
    _center: CFNotificationCenterRef,
    observer: *mut c_void,
    _name: CFStringRef,
    _object: *const c_void,
    _user_info: CFDictionaryRef,
) {
    if observer.is_null() {
        return;
    }
    let obs = unsafe { &*(observer as *const ObserverBox) };
    (obs.callback)(ImeTrigger::SourceChanged);
}

extern "C" fn on_screen_unlocked(
    _center: CFNotificationCenterRef,
    observer: *mut c_void,
    _name: CFStringRef,
    _object: *const c_void,
    _user_info: CFDictionaryRef,
) {
    if observer.is_null() {
        return;
    }
    let obs = unsafe { &*(observer as *const ObserverBox) };
    (obs.callback)(ImeTrigger::ForceResync("screen-unlocked"));
}
