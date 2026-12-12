//! The pad as the runner's SDL3 sees it.
//!
//! The Larp runner reads PlayStation pads (and any other pad XInput does
//! not show) through SDL3: `SDL3.dll`, which it loads by name a few seconds
//! after the mods. Neither its XInput reads nor the mod API's pad see such a
//! pad, so sixm reads it from that SDL3 itself ([`read`]). And while sixm
//! holds the input, the runner's reads of a pad's buttons and axes through
//! SDL3 see it at rest, as its XInput reads do (`game_input`).
//!
//! Every SDL3 export jumps through SDL's own table of functions (its dynamic
//! API: one `jmp [rip+x]`), which lies in SDL3's writable data. The button
//! and axis entries of that table are swapped for ours, which pass each read
//! through unless the input is held. sixm's own reads call SDL's functions
//! straight, and SDL's own calls never use the table. The entries are put
//! back when the mod is unloaded.

use larp_mod_api::{RawPad, pad};

/// SDL3's gamepad buttons (`SDL_GamepadButton`) as the mod API's bits. SDL
/// names them by place: south is Cross on a PlayStation pad, A on an Xbox one.
const BUTTONS: [(i32, u32); 14] = [
    (0, pad::A),
    (1, pad::B),
    (2, pad::X),
    (3, pad::Y),
    (4, pad::VIEW),
    (6, pad::MENU),
    (7, pad::LEFT_STICK),
    (8, pad::RIGHT_STICK),
    (9, pad::LEFT_SHOULDER),
    (10, pad::RIGHT_SHOULDER),
    (11, pad::UP),
    (12, pad::DOWN),
    (13, pad::LEFT),
    (14, pad::RIGHT),
];

/// A pad from SDL3's buttons (`down`) and axes (`axis`: `SDL_GamepadAxis`,
/// -32768 to 32767, sticks down positive; triggers 0 to 32767).
fn pad_from(down: impl Fn(i32) -> bool, axis: impl Fn(i32) -> i16) -> RawPad {
    let stick = |a| (f32::from(axis(a)) / 32767.0).clamp(-1.0, 1.0);
    let trigger = |a| (f32::from(axis(a)) / 32767.0).clamp(0.0, 1.0);
    RawPad {
        connected: 1,
        buttons: BUTTONS
            .iter()
            .filter(|&&(b, _)| down(b))
            .fold(0, |bits, &(_, bit)| bits | bit),
        left_trigger: trigger(4),
        right_trigger: trigger(5),
        left_x: stick(0),
        left_y: -stick(1),
        right_x: stick(2),
        right_y: -stick(3),
    }
}

/// Where an export's `jmp [rip+x]` reads its target: the table entry, if
/// `code` (at `at`) is such a jump, with or without the REX.W prefix MSVC
/// gives it (`48 FF 25`, as SDL3's exports are built).
fn entry_of(code: &[u8], at: usize) -> Option<usize> {
    let (len, disp) = match *code {
        [0x48, 0xFF, 0x25, a, b, c, d, ..] => (7, [a, b, c, d]),
        [0xFF, 0x25, a, b, c, d, ..] => (6, [a, b, c, d]),
        _ => return None,
    };
    (at as isize)
        .checked_add(len + i32::from_le_bytes(disp) as isize)
        .map(|e| e as usize)
}

#[cfg(windows)]
pub use win::{read, take_note, uninstall};

#[cfg(not(windows))]
pub fn read() -> Option<RawPad> {
    None
}
#[cfg(not(windows))]
pub fn take_note() -> Option<String> {
    None
}
#[cfg(not(windows))]
pub fn uninstall() {}

#[cfg(windows)]
mod win {
    use super::*;
    use std::ffi::c_void;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

    type Gamepads = unsafe extern "C" fn(*mut i32) -> *mut u32;
    type FromId = unsafe extern "C" fn(u32) -> *mut c_void;
    type Button = unsafe extern "C" fn(*mut c_void, i32) -> bool;
    type Axis = unsafe extern "C" fn(*mut c_void, i32) -> i16;
    type Free = unsafe extern "C" fn(*mut c_void);
    type Version = unsafe extern "C" fn() -> i32;

    #[derive(Clone, Copy)]
    struct Sdl {
        base: usize,
        gamepads: Gamepads,
        from_id: FromId,
        button: Button,
        axis: Axis,
        free: Free,
    }

    static SDL: Mutex<Option<Sdl>> = Mutex::new(None);
    /// The table entries swapped: (entry, ours, theirs).
    static PATCHES: Mutex<Vec<(usize, usize, usize)>> = Mutex::new(Vec::new());
    static REAL_BUTTON: AtomicUsize = AtomicUsize::new(0);
    static REAL_AXIS: AtomicUsize = AtomicUsize::new(0);
    /// Our functions' calls in flight.
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    /// A line for sixm's log, once.
    static NOTE: Mutex<Option<String>> = Mutex::new(None);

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

    /// The runner's SDL_GetGamepadButton, seeing nothing pressed while sixm
    /// holds the input.
    unsafe extern "C" fn held_button(pad: *mut c_void, button: i32) -> bool {
        let _call = Call::enter();
        let real = REAL_BUTTON.load(Ordering::Acquire);
        if crate::game_input::blocked() || real == 0 {
            return false;
        }
        // SAFETY: SDL's own function, with the runner's arguments.
        let real = unsafe { std::mem::transmute::<usize, Button>(real) };
        // A sixm shortcut's button, while its modifier is held, is not the
        // game's: pressing it opens sixm's menu and not the phone as well.
        if let Some(&(_, bit)) = BUTTONS.iter().find(|&&(b, _)| b == button)
            && bit & !(pad::LEFT_SHOULDER | pad::RIGHT_SHOULDER) != 0
        {
            // SAFETY: as above, for LB and RB.
            let held = unsafe {
                (if real(pad, 9) { pad::LEFT_SHOULDER } else { 0 })
                    | (if real(pad, 10) {
                        pad::RIGHT_SHOULDER
                    } else {
                        0
                    })
            };
            if crate::keys::kept_from_game(held) & bit != 0 {
                return false;
            }
        }
        // SAFETY: as above.
        unsafe { real(pad, button) }
    }

    /// The runner's SDL_GetGamepadAxis, at rest while sixm holds the input.
    unsafe extern "C" fn held_axis(pad: *mut c_void, axis: i32) -> i16 {
        let _call = Call::enter();
        let real = REAL_AXIS.load(Ordering::Acquire);
        if crate::game_input::blocked() || real == 0 {
            return 0;
        }
        // SAFETY: as above.
        unsafe { std::mem::transmute::<usize, Axis>(real)(pad, axis) }
    }

    fn note(text: String) {
        *NOTE.lock().unwrap_or_else(|e| e.into_inner()) = Some(text);
    }

    /// A line for sixm's log, if one is waiting.
    pub fn take_note() -> Option<String> {
        NOTE.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// SDL3 in this process, once the runner has loaded it; its entries
    /// swapped the first time it is found.
    fn sdl() -> Option<Sdl> {
        let mut held = SDL.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: a lookup of a module already loaded; no reference is taken.
        let base = unsafe { GetModuleHandleW(windows_sys::w!("SDL3.dll")) } as usize;
        if base == 0 {
            *held = None;
            return None;
        }
        if let Some(sdl) = *held
            && sdl.base == base
        {
            return Some(sdl);
        }
        // SAFETY: the module is loaded; each export is looked up by name.
        let found = unsafe { find(base) };
        match found {
            Ok(sdl) => {
                *held = Some(sdl);
                Some(sdl)
            }
            Err(e) => {
                note(format!("pad: SDL3 is loaded but cannot be read: {e}"));
                *held = None;
                None
            }
        }
    }

    unsafe fn export(base: usize, name: &[u8]) -> Result<usize, String> {
        // SAFETY: a lookup in a loaded module by a NUL-ended name.
        unsafe { GetProcAddress(base as _, name.as_ptr()) }
            .map(|f| f as usize)
            .ok_or_else(|| format!("no {}", String::from_utf8_lossy(&name[..name.len() - 1])))
    }

    /// The module's extent, from its PE headers.
    unsafe fn image_size(base: usize) -> Option<usize> {
        // SAFETY: the headers of a loaded image, read in place.
        unsafe {
            let p = base as *const u8;
            if std::ptr::read_unaligned(p.cast::<u16>()) != 0x5A4D {
                return None;
            }
            let nt = p.add(std::ptr::read_unaligned(p.add(0x3C).cast::<u32>()) as usize);
            if std::ptr::read_unaligned(nt.cast::<u32>()) != 0x4550 {
                return None;
            }
            // OptionalHeader.SizeOfImage.
            Some(std::ptr::read_unaligned(nt.add(0x50).cast::<u32>()) as usize)
        }
    }

    unsafe fn find(base: usize) -> Result<Sdl, String> {
        // SAFETY: exports of the loaded SDL3, called as SDL3 declares them.
        unsafe {
            let size = image_size(base).ok_or("not a module")?;
            // Any first call fills SDL's table of functions, which is then
            // read as it will stay.
            std::mem::transmute::<usize, Version>(export(base, b"SDL_GetVersion\0")?)();
            let entry = |name: &[u8]| -> Result<(usize, usize), String> {
                let f = export(base, name)?;
                let code = std::slice::from_raw_parts(f as *const u8, 7);
                let entry = entry_of(code, f)
                    .filter(|&e| e >= base && e + 8 <= base + size && e % 8 == 0)
                    .ok_or_else(|| "not SDL's dynamic API".to_owned())?;
                let real = (*(entry as *const AtomicUsize)).load(Ordering::Acquire);
                if real < base || real >= base + size {
                    return Err("its table points outside SDL3".into());
                }
                Ok((entry, real))
            };
            let (button_entry, button) = entry(b"SDL_GetGamepadButton\0")?;
            let (axis_entry, axis) = entry(b"SDL_GetGamepadAxis\0")?;
            let (_, gamepads) = entry(b"SDL_GetGamepads\0")?;
            let (_, from_id) = entry(b"SDL_GetGamepadFromID\0")?;
            let (_, free) = entry(b"SDL_free\0")?;
            REAL_BUTTON.store(button, Ordering::Release);
            REAL_AXIS.store(axis, Ordering::Release);
            let mut patches = PATCHES.lock().unwrap_or_else(|e| e.into_inner());
            if patches.is_empty() {
                for (entry, ours, theirs) in [
                    (button_entry, held_button as *const () as usize, button),
                    (axis_entry, held_axis as *const () as usize, axis),
                ] {
                    let slot = &*(entry as *const AtomicUsize);
                    if slot
                        .compare_exchange(theirs, ours, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                    {
                        patches.push((entry, ours, theirs));
                    }
                }
                note(format!(
                    "pad: reading the runner's SDL3 pads; its button and axis reads held back while sixm holds the input ({} entries)",
                    patches.len()
                ));
            }
            Ok(Sdl {
                base,
                gamepads: std::mem::transmute::<usize, Gamepads>(gamepads),
                from_id: std::mem::transmute::<usize, FromId>(from_id),
                button: std::mem::transmute::<usize, Button>(button),
                axis: std::mem::transmute::<usize, Axis>(axis),
                free: std::mem::transmute::<usize, Free>(free),
            })
        }
    }

    /// The first pad the runner has open through SDL3, if one.
    pub fn read() -> Option<RawPad> {
        let sdl = sdl()?;
        // SAFETY: SDL3's own functions; it locks its pads for each call. The
        // list it returns is ours to free.
        unsafe {
            let mut count = 0i32;
            let ids = (sdl.gamepads)(&mut count);
            if ids.is_null() {
                return None;
            }
            let pad = std::slice::from_raw_parts(ids, count.max(0) as usize)
                .iter()
                .map(|&id| (sdl.from_id)(id))
                .find(|p| !p.is_null());
            (sdl.free)(ids.cast());
            let pad = pad?;
            Some(pad_from(|b| (sdl.button)(pad, b), |a| (sdl.axis)(pad, a)))
        }
    }

    /// Puts SDL's table back, once no call of ours is in flight.
    pub fn uninstall() {
        for (entry, ours, theirs) in PATCHES.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
            // SAFETY: an entry of SDL's table, found and checked when swapped.
            let slot = unsafe { &*(entry as *const AtomicUsize) };
            let _ = slot.compare_exchange(ours, theirs, Ordering::AcqRel, Ordering::Acquire);
        }
        *SDL.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let until = Instant::now() + Duration::from_secs(1);
        while ACTIVE.load(Ordering::Acquire) != 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dynamic_api_jump_names_its_table_entry() {
        // SDL3.dll's SDL_GetGamepadButton and SDL_free, as built.
        let button = [0x48, 0xFF, 0x25, 0x71, 0x08, 0x23, 0x00];
        assert_eq!(entry_of(&button, 0x1_8006_6630), Some(0x1_8029_6EA8));
        let free = [0x48, 0xFF, 0x25, 0x99, 0xE7, 0x22, 0x00];
        assert_eq!(entry_of(&free, 0x1_8006_9DC0), Some(0x1_8029_8560));
        // Without the prefix, and backwards.
        assert_eq!(
            entry_of(&[0xFF, 0x25, 0xF0, 0xFF, 0xFF, 0xFF, 0xCC], 0x1000),
            Some(0x1000 + 6 - 16)
        );
        // Not a jump through the table.
        assert_eq!(
            entry_of(&[0x48, 0x89, 0x5C, 0x24, 0x08, 0x00, 0x00], 0x1000),
            None
        );
        assert_eq!(entry_of(&[0x48, 0xFF, 0x25], 0x1000), None);
    }

    #[test]
    fn sdl_buttons_and_axes_become_the_mod_apis() {
        // Cross, Circle, the D-pad's up and R1 held; left stick pushed up.
        let held = [0, 1, 10, 11];
        let p = pad_from(
            |b| held.contains(&b),
            |a| match a {
                1 => -32768,
                5 => 32767,
                _ => 0,
            },
        );
        assert_eq!(p.buttons, pad::A | pad::B | pad::RIGHT_SHOULDER | pad::UP);
        assert_eq!(p.left_y, 1.0);
        assert_eq!(p.right_trigger, 1.0);
        assert_eq!(p.left_trigger, 0.0);
        // The guide button means nothing to the mod API.
        assert_eq!(pad_from(|b| b == 5, |_| 0).buttons, 0);
    }

    /// The table swapped and put back in a real SDL3, and a pad read through
    /// it if one is connected.
    #[cfg(windows)]
    #[test]
    #[ignore = "set SIXM_TEST_SDL3 to an SDL3.dll (Larp's, in its bin folder)"]
    fn the_table_is_swapped_and_put_back_in_a_real_sdl3() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        let Ok(path) = std::env::var("SIXM_TEST_SDL3") else {
            return;
        };
        let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
        // SAFETY: SDL3 loaded and called as it declares; the table entry is
        // read where its export's jump reads it.
        unsafe {
            let module = LoadLibraryW(wide.as_ptr());
            assert!(!module.is_null(), "SDL3 not loaded from {path}");
            let get = |name: &[u8]| GetProcAddress(module, name.as_ptr()).unwrap() as usize;
            let init: unsafe extern "C" fn(u32) -> bool = std::mem::transmute(get(b"SDL_Init\0"));
            assert!(init(0x2000), "SDL_INIT_GAMEPAD");
            // The runner opens its pads: so does this.
            let list: unsafe extern "C" fn(*mut i32) -> *mut u32 =
                std::mem::transmute(get(b"SDL_GetGamepads\0"));
            let open: unsafe extern "C" fn(u32) -> *mut std::ffi::c_void =
                std::mem::transmute(get(b"SDL_OpenGamepad\0"));
            let mut n = 0;
            let ids = list(&mut n);
            for i in 0..n.max(0) as usize {
                open(*ids.add(i));
            }
            let export = get(b"SDL_GetGamepadButton\0");
            let entry =
                entry_of(std::slice::from_raw_parts(export as *const u8, 7), export).unwrap();
            let theirs = (*(entry as *const AtomicUsize)).load(Ordering::Acquire);

            let pad = read();
            eprintln!("pads: {n}; first read: {pad:?}");
            assert_eq!(n > 0, pad.is_some());
            let now = (*(entry as *const AtomicUsize)).load(Ordering::Acquire);
            assert_ne!(now, theirs, "the button entry is ours");
            // The export now runs ours, which passes the read on.
            let button: unsafe extern "C" fn(*mut std::ffi::c_void, i32) -> bool =
                std::mem::transmute(export);
            let _ = button(std::ptr::null_mut(), 0);

            uninstall();
            assert_eq!(
                (*(entry as *const AtomicUsize)).load(Ordering::Acquire),
                theirs,
                "put back"
            );
        }
    }
}
