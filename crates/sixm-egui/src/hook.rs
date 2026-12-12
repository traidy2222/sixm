//! The swap chain's presents, hooked after the fact.
//!
//! A swap chain of our own (on a hidden window) shares its vtable with the
//! game's, so patching ours patches the game's. The queue the game presents
//! with is asked of its swap chain; where that is refused, it is the first
//! direct queue seen executing lists on the swap chain's device.

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows_core::{HRESULT, IUnknown, Interface};
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW,
};
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};

use crate::paint;

type Present = unsafe extern "system" fn(*mut c_void, u32, u32) -> HRESULT;
type Present1 = unsafe extern "system" fn(*mut c_void, u32, u32, *const c_void) -> HRESULT;
type Execute = unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void);

const SLOT_PRESENT: usize = 8;
const SLOT_PRESENT1: usize = 22;
const SLOT_EXECUTE: usize = 10;

static PRESENT: AtomicUsize = AtomicUsize::new(0);
static PRESENT1: AtomicUsize = AtomicUsize::new(0);
static EXECUTE: AtomicUsize = AtomicUsize::new(0);
static INSTALLED: AtomicBool = AtomicBool::new(false);
/// The hooks pass straight through: set while they are being taken out.
static OFF: AtomicBool = AtomicBool::new(false);
/// Hooked calls in flight.
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
/// A direct queue seen executing lists, held with a reference.
static SEEN_QUEUE: AtomicUsize = AtomicUsize::new(0);
/// Where each hook was put: the slot, our function and what was there.
static PATCHES: Mutex<Vec<(usize, usize, usize)>> = Mutex::new(Vec::new());

struct Call;

impl Call {
    fn enter() -> Self {
        ACTIVE.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::AcqRel);
    }
}

pub fn installed() -> bool {
    INSTALLED.load(Ordering::Acquire)
}

/// Puts `hook` in `object`'s vtable at `index`, keeping what was there.
unsafe fn patch(object: *mut c_void, index: usize, hook: usize, original: &AtomicUsize) -> bool {
    // SAFETY: a COM object: its first word is its vtable, which has this slot.
    unsafe {
        let slot = (*(object as *const *mut usize)).add(index);
        let was = slot.read();
        if was == hook {
            return true;
        }
        let mut old = 0;
        if VirtualProtect(slot.cast(), 8, PAGE_READWRITE, &mut old) == 0 {
            return false;
        }
        original.store(was, Ordering::Release);
        slot.write(hook);
        VirtualProtect(slot.cast(), 8, old, &mut old);
        PATCHES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((slot as usize, hook, was));
        true
    }
}

pub fn install() -> Result<(), String> {
    if INSTALLED.load(Ordering::Acquire) {
        return Ok(());
    }
    OFF.store(false, Ordering::Release);
    // SAFETY: objects of our own, used and dropped here; only their classes' vtables are kept.
    unsafe {
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        let window = CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            8,
            8,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        );
        if window.is_null() {
            return Err("egui: no window for a swap chain of our own".into());
        }
        let result = (|| -> Result<(), String> {
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device)
                .map_err(|e| format!("egui: no D3D12 device: {e}"))?;
            let device = device.ok_or("egui: no D3D12 device")?;
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .map_err(|e| format!("egui: no queue: {e}"))?;
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))
                .map_err(|e| format!("egui: no DXGI factory: {e}"))?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: 8,
                Height: 8,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                ..Default::default()
            };
            let chain = factory
                .CreateSwapChainForHwnd(&queue, HWND(window), &desc, None, None)
                .map_err(|e| format!("egui: no swap chain of our own: {e}"))?;
            let ok = patch(
                queue.as_raw(),
                SLOT_EXECUTE,
                execute as *const () as usize,
                &EXECUTE,
            ) && patch(
                chain.as_raw(),
                SLOT_PRESENT,
                present as *const () as usize,
                &PRESENT,
            ) && patch(
                chain.as_raw(),
                SLOT_PRESENT1,
                present1 as *const () as usize,
                &PRESENT1,
            );
            if ok {
                Ok(())
            } else {
                Err("egui: a vtable could not be written".into())
            }
        })();
        DestroyWindow(window);
        if result.is_err() {
            restore();
        } else {
            INSTALLED.store(true, Ordering::Release);
        }
        result
    }
}

/// Puts back every slot that still holds our hook. `false` if another hook
/// was put over one of ours, which must then stay.
fn restore() -> bool {
    let mut clean = true;
    let mut patches = PATCHES.lock().unwrap_or_else(|e| e.into_inner());
    for &(slot, hook, was) in patches.iter().rev() {
        let slot = slot as *mut usize;
        // SAFETY: a vtable slot written before, in a module held for the process.
        unsafe {
            if slot.read() != hook {
                clean = false;
                continue;
            }
            let mut old = 0;
            if VirtualProtect(slot.cast(), 8, PAGE_READWRITE, &mut old) == 0 {
                clean = false;
                continue;
            }
            slot.write(was);
            VirtualProtect(slot.cast(), 8, old, &mut old);
        }
    }
    patches.clear();
    clean
}

pub fn uninstall() {
    if !INSTALLED.swap(false, Ordering::AcqRel) {
        return;
    }
    OFF.store(true, Ordering::Release);
    if !restore() {
        // Someone hooked over us and still calls our functions: keep this
        // module in the process, where they now only pass through.
        let mut module = std::ptr::null_mut();
        // SAFETY: an address inside this module.
        unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
                uninstall as *const () as *const u16,
                &mut module,
            )
        };
    }
    let until = Instant::now() + Duration::from_secs(1);
    while ACTIVE.load(Ordering::Acquire) != 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(1));
    }
    paint::release();
    let queue = SEEN_QUEUE.swap(0, Ordering::AcqRel) as *mut c_void;
    if !queue.is_null() {
        // SAFETY: the reference taken in `execute`.
        drop(unsafe { ID3D12CommandQueue::from_raw(queue) });
    }
}

/// The queue `chain` presents with.
pub unsafe fn queue_of(chain: &IDXGISwapChain3) -> Option<ID3D12CommandQueue> {
    // SAFETY: the chain presenting now; the seen queue is held with a reference.
    unsafe {
        if let Ok(queue) = chain.GetDevice::<ID3D12CommandQueue>() {
            return Some(queue);
        }
        let seen = SEEN_QUEUE.load(Ordering::Acquire) as *mut c_void;
        let queue = ID3D12CommandQueue::from_raw_borrowed(&seen)?.clone();
        let device: ID3D12Device = chain.GetDevice().ok()?;
        let mut of_queue: Option<ID3D12Device> = None;
        queue.GetDevice(&mut of_queue).ok()?;
        (of_queue?.as_raw() == device.as_raw()).then_some(queue)
    }
}

unsafe extern "system" fn execute(queue: *mut c_void, count: u32, lists: *const *mut c_void) {
    let _call = Call::enter();
    // SAFETY: the queue executing now, then the method as it was.
    unsafe {
        if SEEN_QUEUE.load(Ordering::Acquire) == 0
            && !OFF.load(Ordering::Acquire)
            && let Some(unknown) = IUnknown::from_raw_borrowed(&queue)
            && let Ok(found) = unknown.cast::<ID3D12CommandQueue>()
            && found.GetDesc().Type == D3D12_COMMAND_LIST_TYPE_DIRECT
        {
            let raw = found.into_raw();
            if SEEN_QUEUE
                .compare_exchange(0, raw as usize, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                drop(ID3D12CommandQueue::from_raw(raw));
            }
        }
        let original: Execute = std::mem::transmute(EXECUTE.load(Ordering::Acquire));
        original(queue, count, lists);
    }
}

thread_local! {
    /// Presents of ours under way on this thread.
    static DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// One present of ours on this thread, counted while it runs: a present
/// that reaches us again from inside another (one method calling the other,
/// or a hook laid over ours calling back) draws nothing more.
struct Present0;

impl Present0 {
    /// Whether this is the outermost present.
    fn enter() -> (Self, bool) {
        let depth = DEPTH.with(|d| {
            d.set(d.get() + 1);
            d.get()
        });
        (Self, depth == 1)
    }
}

impl Drop for Present0 {
    fn drop(&mut self) {
        DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

unsafe fn draw(chain: *mut c_void, flags: u32, outermost: bool) {
    // A test present shows nothing.
    if !outermost || OFF.load(Ordering::Acquire) || flags & DXGI_PRESENT_TEST.0 != 0 {
        return;
    }
    // SAFETY: the chain presenting now.
    if let Err(e) = unsafe { paint::frame(chain) } {
        crate::fail(format!("egui: not drawn: {e}"));
    }
}

unsafe extern "system" fn present(chain: *mut c_void, interval: u32, flags: u32) -> HRESULT {
    let _call = Call::enter();
    let (_present, outermost) = Present0::enter();
    // SAFETY: draws on the chain presenting, then the method as it was.
    unsafe {
        draw(chain, flags, outermost);
        let original: Present = std::mem::transmute(PRESENT.load(Ordering::Acquire));
        original(chain, interval, flags)
    }
}

unsafe extern "system" fn present1(
    chain: *mut c_void,
    interval: u32,
    flags: u32,
    parameters: *const c_void,
) -> HRESULT {
    let _call = Call::enter();
    let (_present, outermost) = Present0::enter();
    // SAFETY: as `present`.
    unsafe {
        draw(chain, flags, outermost);
        let original: Present1 = std::mem::transmute(PRESENT1.load(Ordering::Acquire));
        original(chain, interval, flags, parameters)
    }
}
