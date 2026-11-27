use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::ptr;
use std::rc::Rc;

use chordis_bridge_core::{DeviceId, DeviceInfo};
use chordis_bridge_protocol::{REPORT_SIZE, USAGE, USAGE_PAGE};

use super::{HidEvent, HidTransport};

type CFIndex = isize;
type CFTypeID = usize;
type CFAllocatorRef = *const c_void;
type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFNumberRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFMutableDictionaryRef = *mut c_void;
type CFRunLoopRef = *mut c_void;
type IOHIDManagerRef = *mut c_void;
type IOHIDDeviceRef = *mut c_void;
type IOReturn = i32;
type IOOptionBits = u32;
type IOHIDReportType = u32;

const K_IO_RETURN_SUCCESS: IOReturn = 0;
const K_IO_HID_OPTIONS_TYPE_NONE: IOOptionBits = 0;
const K_IO_HID_REPORT_TYPE_OUTPUT: IOHIDReportType = 1;
const K_CF_NUMBER_SINT32_TYPE: CFIndex = 3;
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const INPUT_REPORT_BUF_SIZE: usize = 64;

type IOHIDDeviceCallback =
    extern "C" fn(context: *mut c_void, result: IOReturn, sender: *mut c_void, device: IOHIDDeviceRef);

type IOHIDReportCallback = extern "C" fn(
    context: *mut c_void,
    result: IOReturn,
    sender: *mut c_void,
    report_type: IOHIDReportType,
    report_id: u32,
    report: *mut u8,
    report_length: CFIndex,
);

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFAllocatorDefault: CFAllocatorRef;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    static kCFRunLoopDefaultMode: CFStringRef;

    fn CFRelease(cf: CFTypeRef);
    fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
    fn CFStringGetTypeID() -> CFTypeID;
    fn CFNumberGetTypeID() -> CFTypeID;
    fn CFRunLoopGetMain() -> CFRunLoopRef;

    fn CFDictionaryCreateMutable(
        allocator: CFAllocatorRef,
        capacity: CFIndex,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFMutableDictionaryRef;
    fn CFDictionarySetValue(dict: CFMutableDictionaryRef, key: *const c_void, value: *const c_void);

    fn CFNumberCreate(
        allocator: CFAllocatorRef,
        the_type: CFIndex,
        value_ptr: *const c_void,
    ) -> CFNumberRef;
    fn CFNumberGetValue(number: CFNumberRef, the_type: CFIndex, value_ptr: *mut c_void) -> u8;

    fn CFStringCreateWithCString(
        alloc: CFAllocatorRef,
        c_str: *const c_char,
        encoding: u32,
    ) -> CFStringRef;
    fn CFStringGetLength(the_string: CFStringRef) -> CFIndex;
    fn CFStringGetMaximumSizeForEncoding(length: CFIndex, encoding: u32) -> CFIndex;
    fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: CFIndex,
        encoding: u32,
    ) -> u8;
}

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOHIDManagerCreate(allocator: CFAllocatorRef, options: IOOptionBits) -> IOHIDManagerRef;
    fn IOHIDManagerSetDeviceMatching(manager: IOHIDManagerRef, matching: CFDictionaryRef);
    fn IOHIDManagerRegisterDeviceMatchingCallback(
        manager: IOHIDManagerRef,
        callback: Option<IOHIDDeviceCallback>,
        context: *mut c_void,
    );
    fn IOHIDManagerRegisterDeviceRemovalCallback(
        manager: IOHIDManagerRef,
        callback: Option<IOHIDDeviceCallback>,
        context: *mut c_void,
    );
    fn IOHIDManagerScheduleWithRunLoop(
        manager: IOHIDManagerRef,
        run_loop: CFRunLoopRef,
        run_loop_mode: CFStringRef,
    );
    fn IOHIDManagerUnscheduleFromRunLoop(
        manager: IOHIDManagerRef,
        run_loop: CFRunLoopRef,
        run_loop_mode: CFStringRef,
    );
    fn IOHIDManagerOpen(manager: IOHIDManagerRef, options: IOOptionBits) -> IOReturn;
    fn IOHIDManagerClose(manager: IOHIDManagerRef, options: IOOptionBits) -> IOReturn;

    fn IOHIDDeviceOpen(device: IOHIDDeviceRef, options: IOOptionBits) -> IOReturn;
    fn IOHIDDeviceClose(device: IOHIDDeviceRef, options: IOOptionBits) -> IOReturn;
    fn IOHIDDeviceGetProperty(device: IOHIDDeviceRef, key: CFStringRef) -> CFTypeRef;
    fn IOHIDDeviceRegisterInputReportCallback(
        device: IOHIDDeviceRef,
        report: *mut u8,
        report_length: CFIndex,
        callback: Option<IOHIDReportCallback>,
        context: *mut c_void,
    );
    fn IOHIDDeviceSetReport(
        device: IOHIDDeviceRef,
        report_type: IOHIDReportType,
        report_id: CFIndex,
        report: *const u8,
        report_length: CFIndex,
    ) -> IOReturn;
}

type EventHandler = Box<dyn Fn(HidEvent)>;

struct DeviceCallbackCtx {
    inner_ptr: *const RefCell<Inner>,
    device_id: DeviceId,
}

struct DeviceEntry {
    device: IOHIDDeviceRef,
    _report_buf: Box<[u8; INPUT_REPORT_BUF_SIZE]>,
    _cb_ctx: Box<DeviceCallbackCtx>,
}

struct Inner {
    manager: IOHIDManagerRef,
    next_id: u64,
    by_id: HashMap<DeviceId, DeviceEntry>,
    by_ptr: HashMap<usize, DeviceId>,
    handler: EventHandler,
}

/// macOS `IOKit.hid` transport matching Usage Page `0xFF9C` / Usage `0x01`
/// across both USB and BLE HID devices on the main `CFRunLoop`.
pub struct MacosHidTransport {
    inner: Rc<RefCell<Inner>>,
    /// Raw pointer kept alive for IOKit C callbacks; balanced in `Drop`.
    raw_ctx: *const RefCell<Inner>,
}

impl MacosHidTransport {
    pub fn start<F>(handler: F) -> Result<Self, String>
    where
        F: Fn(HidEvent) + 'static,
    {
        unsafe {
            let manager = IOHIDManagerCreate(kCFAllocatorDefault, K_IO_HID_OPTIONS_TYPE_NONE);
            if manager.is_null() {
                return Err("IOHIDManagerCreate returned null".to_string());
            }

            let matching = create_matching_dict(USAGE_PAGE as i32, USAGE as i32)?;
            IOHIDManagerSetDeviceMatching(manager, matching as CFDictionaryRef);
            CFRelease(matching as CFTypeRef);

            let inner = Rc::new(RefCell::new(Inner {
                manager,
                next_id: 1,
                by_id: HashMap::new(),
                by_ptr: HashMap::new(),
                handler: Box::new(handler),
            }));

            let raw_ctx = Rc::into_raw(Rc::clone(&inner));
            let ctx_void = raw_ctx as *mut c_void;

            IOHIDManagerRegisterDeviceMatchingCallback(manager, Some(on_device_matched), ctx_void);
            IOHIDManagerRegisterDeviceRemovalCallback(manager, Some(on_device_removed), ctx_void);
            IOHIDManagerScheduleWithRunLoop(manager, CFRunLoopGetMain(), kCFRunLoopDefaultMode);

            let ret = IOHIDManagerOpen(manager, K_IO_HID_OPTIONS_TYPE_NONE);
            if ret != K_IO_RETURN_SUCCESS {
                IOHIDManagerRegisterDeviceMatchingCallback(manager, None, ptr::null_mut());
                IOHIDManagerRegisterDeviceRemovalCallback(manager, None, ptr::null_mut());
                IOHIDManagerUnscheduleFromRunLoop(
                    manager,
                    CFRunLoopGetMain(),
                    kCFRunLoopDefaultMode,
                );
                CFRelease(manager as CFTypeRef);
                drop(Rc::from_raw(raw_ctx));
                return Err(format!("IOHIDManagerOpen failed: IOReturn 0x{:08X}", ret as u32));
            }

            Ok(Self { inner, raw_ctx })
        }
    }
}

impl HidTransport for MacosHidTransport {
    fn send_report(&self, device_id: DeviceId, report: &[u8; REPORT_SIZE]) -> Result<(), String> {
        let device = {
            let inner = self.inner.borrow();
            inner
                .by_id
                .get(&device_id)
                .map(|entry| entry.device)
                .ok_or_else(|| format!("device {} is no longer attached", device_id.0))?
        };

        let ret = unsafe {
            IOHIDDeviceSetReport(
                device,
                K_IO_HID_REPORT_TYPE_OUTPUT,
                0, // Report ID 0 (no Report ID in Chordis descriptor)
                report.as_ptr(),
                report.len() as CFIndex,
            )
        };
        if ret == K_IO_RETURN_SUCCESS {
            Ok(())
        } else {
            Err(format!(
                "IOHIDDeviceSetReport failed: IOReturn 0x{:08X}",
                ret as u32
            ))
        }
    }
}

impl Drop for MacosHidTransport {
    fn drop(&mut self) {
        unsafe {
            let manager = {
                let mut inner = self.inner.borrow_mut();
                for (_, entry) in inner.by_id.drain() {
                    IOHIDDeviceRegisterInputReportCallback(
                        entry.device,
                        ptr::null_mut(),
                        0,
                        None,
                        ptr::null_mut(),
                    );
                    let _ = IOHIDDeviceClose(entry.device, K_IO_HID_OPTIONS_TYPE_NONE);
                }
                inner.by_ptr.clear();
                inner.manager
            };

            if !manager.is_null() {
                IOHIDManagerRegisterDeviceMatchingCallback(manager, None, ptr::null_mut());
                IOHIDManagerRegisterDeviceRemovalCallback(manager, None, ptr::null_mut());
                IOHIDManagerUnscheduleFromRunLoop(
                    manager,
                    CFRunLoopGetMain(),
                    kCFRunLoopDefaultMode,
                );
                let _ = IOHIDManagerClose(manager, K_IO_HID_OPTIONS_TYPE_NONE);
                CFRelease(manager as CFTypeRef);
            }

            // Balance the Rc::into_raw performed in start().
            drop(Rc::from_raw(self.raw_ctx));
        }
    }
}

extern "C" fn on_device_matched(
    context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    device: IOHIDDeviceRef,
) {
    if context.is_null() || device.is_null() {
        return;
    }
    let cell = unsafe { &*(context as *const RefCell<Inner>) };
    let ptr_key = device as usize;

    let info_and_emit: Option<(DeviceInfo, *const dyn Fn(HidEvent))> = {
        let mut inner = cell.borrow_mut();
        if inner.by_ptr.contains_key(&ptr_key) {
            return;
        }

        let open_ret = unsafe { IOHIDDeviceOpen(device, K_IO_HID_OPTIONS_TYPE_NONE) };
        if open_ret != K_IO_RETURN_SUCCESS {
            crate::log::info(&format!(
                "IOHIDDeviceOpen failed: IOReturn 0x{:08X}",
                open_ret as u32
            ));
            return;
        }

        let device_id = DeviceId(inner.next_id);
        inner.next_id = inner.next_id.saturating_add(1);

        let name = read_device_string_prop(device, "Product")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("Chordis HID #{}", device_id.0));
        let transport = read_device_string_prop(device, "Transport")
            .map(normalize_transport_name)
            .unwrap_or_else(|| "HID".to_string());
        let vendor_id = read_device_i32_prop(device, "VendorID").unwrap_or(0) as u16;
        let product_id = read_device_i32_prop(device, "ProductID").unwrap_or(0) as u16;

        let mut report_buf = Box::new([0u8; INPUT_REPORT_BUF_SIZE]);
        let mut cb_ctx = Box::new(DeviceCallbackCtx {
            inner_ptr: context as *const RefCell<Inner>,
            device_id,
        });

        let buf_ptr = report_buf.as_mut_ptr();
        let cb_ctx_ptr = (&mut *cb_ctx) as *mut DeviceCallbackCtx as *mut c_void;

        unsafe {
            IOHIDDeviceRegisterInputReportCallback(
                device,
                buf_ptr,
                INPUT_REPORT_BUF_SIZE as CFIndex,
                Some(on_input_report),
                cb_ctx_ptr,
            );
        }

        inner.by_ptr.insert(ptr_key, device_id);
        inner.by_id.insert(
            device_id,
            DeviceEntry {
                device,
                _report_buf: report_buf,
                _cb_ctx: cb_ctx,
            },
        );

        let info = DeviceInfo {
            id: device_id,
            name,
            transport,
            vendor_id,
            product_id,
        };
        let handler_ptr: *const dyn Fn(HidEvent) = &*inner.handler;
        Some((info, handler_ptr))
    };

    if let Some((info, handler_ptr)) = info_and_emit {
        // RefCell borrow is dropped before invoking handler (which may call send_report).
        unsafe { (*handler_ptr)(HidEvent::Attached(info)) };
    }
}

extern "C" fn on_device_removed(
    context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    device: IOHIDDeviceRef,
) {
    if context.is_null() || device.is_null() {
        return;
    }
    let cell = unsafe { &*(context as *const RefCell<Inner>) };
    let ptr_key = device as usize;

    let removed: Option<(DeviceId, *const dyn Fn(HidEvent))> = {
        let mut inner = cell.borrow_mut();
        let Some(device_id) = inner.by_ptr.remove(&ptr_key) else {
            return;
        };
        if let Some(entry) = inner.by_id.remove(&device_id) {
            unsafe {
                IOHIDDeviceRegisterInputReportCallback(
                    entry.device,
                    ptr::null_mut(),
                    0,
                    None,
                    ptr::null_mut(),
                );
                let _ = IOHIDDeviceClose(entry.device, K_IO_HID_OPTIONS_TYPE_NONE);
            }
        }
        let handler_ptr: *const dyn Fn(HidEvent) = &*inner.handler;
        Some((device_id, handler_ptr))
    };

    if let Some((device_id, handler_ptr)) = removed {
        unsafe { (*handler_ptr)(HidEvent::Detached(device_id)) };
    }
}

extern "C" fn on_input_report(
    context: *mut c_void,
    result: IOReturn,
    _sender: *mut c_void,
    _report_type: IOHIDReportType,
    _report_id: u32,
    report: *mut u8,
    report_length: CFIndex,
) {
    if result != K_IO_RETURN_SUCCESS || context.is_null() || report.is_null() || report_length <= 0 {
        return;
    }
    let cb_ctx = unsafe { &*(context as *const DeviceCallbackCtx) };
    let len = (report_length as usize).min(INPUT_REPORT_BUF_SIZE);
    let data = unsafe { std::slice::from_raw_parts(report, len) }.to_vec();

    let handler_ptr: *const dyn Fn(HidEvent) = {
        let cell = unsafe { &*cb_ctx.inner_ptr };
        let inner = cell.borrow();
        &*inner.handler
    };

    unsafe {
        (*handler_ptr)(HidEvent::Report {
            device_id: cb_ctx.device_id,
            data,
        })
    };
}

unsafe fn create_matching_dict(
    usage_page: i32,
    usage: i32,
) -> Result<CFMutableDictionaryRef, String> {
    let dict = CFDictionaryCreateMutable(
        kCFAllocatorDefault,
        2,
        &kCFTypeDictionaryKeyCallBacks,
        &kCFTypeDictionaryValueCallBacks,
    );
    if dict.is_null() {
        return Err("CFDictionaryCreateMutable returned null".to_string());
    }

    set_dict_i32(dict, "DeviceUsagePage", usage_page)?;
    set_dict_i32(dict, "DeviceUsage", usage)?;
    Ok(dict)
}

unsafe fn set_dict_i32(
    dict: CFMutableDictionaryRef,
    key_name: &str,
    value: i32,
) -> Result<(), String> {
    let c_key = CString::new(key_name).map_err(|e| e.to_string())?;
    let cf_key = CFStringCreateWithCString(
        kCFAllocatorDefault,
        c_key.as_ptr(),
        K_CF_STRING_ENCODING_UTF8,
    );
    if cf_key.is_null() {
        return Err(format!("CFStringCreateWithCString failed for {key_name}"));
    }

    let cf_num = CFNumberCreate(
        kCFAllocatorDefault,
        K_CF_NUMBER_SINT32_TYPE,
        (&value as *const i32).cast::<c_void>(),
    );
    if cf_num.is_null() {
        CFRelease(cf_key);
        return Err(format!("CFNumberCreate failed for {key_name}"));
    }

    CFDictionarySetValue(dict, cf_key, cf_num);
    CFRelease(cf_num);
    CFRelease(cf_key);
    Ok(())
}

fn read_device_string_prop(device: IOHIDDeviceRef, key_name: &str) -> Option<String> {
    let c_key = CString::new(key_name).ok()?;
    unsafe {
        let cf_key = CFStringCreateWithCString(
            kCFAllocatorDefault,
            c_key.as_ptr(),
            K_CF_STRING_ENCODING_UTF8,
        );
        if cf_key.is_null() {
            return None;
        }
        let val = IOHIDDeviceGetProperty(device, cf_key);
        CFRelease(cf_key);
        if val.is_null() || CFGetTypeID(val) != CFStringGetTypeID() {
            return None;
        }
        cf_string_to_rust(val)
    }
}

fn read_device_i32_prop(device: IOHIDDeviceRef, key_name: &str) -> Option<i32> {
    let c_key = CString::new(key_name).ok()?;
    unsafe {
        let cf_key = CFStringCreateWithCString(
            kCFAllocatorDefault,
            c_key.as_ptr(),
            K_CF_STRING_ENCODING_UTF8,
        );
        if cf_key.is_null() {
            return None;
        }
        let val = IOHIDDeviceGetProperty(device, cf_key);
        CFRelease(cf_key);
        if val.is_null() || CFGetTypeID(val) != CFNumberGetTypeID() {
            return None;
        }
        let mut out: i32 = 0;
        if CFNumberGetValue(
            val,
            K_CF_NUMBER_SINT32_TYPE,
            (&mut out as *mut i32).cast::<c_void>(),
        ) != 0
        {
            Some(out)
        } else {
            None
        }
    }
}

pub(crate) unsafe fn cf_string_to_rust(cf_str: CFStringRef) -> Option<String> {
    if cf_str.is_null() {
        return None;
    }
    let len = CFStringGetLength(cf_str);
    let max_size = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) + 1;
    if max_size <= 0 {
        return Some(String::new());
    }
    let mut buf = vec![0u8; max_size as usize];
    if CFStringGetCString(
        cf_str,
        buf.as_mut_ptr().cast::<c_char>(),
        max_size,
        K_CF_STRING_ENCODING_UTF8,
    ) == 0
    {
        return None;
    }
    let c_str = CStr::from_ptr(buf.as_ptr().cast::<c_char>());
    Some(c_str.to_string_lossy().into_owned())
}

fn normalize_transport_name(raw: String) -> String {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("BluetoothLowEnergy")
        || trimmed.eq_ignore_ascii_case("Bluetooth Low Energy")
        || trimmed.eq_ignore_ascii_case("Bluetooth")
    {
        "BLE".to_string()
    } else {
        trimmed.to_string()
    }
}
