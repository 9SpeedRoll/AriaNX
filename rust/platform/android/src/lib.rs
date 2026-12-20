//! SDLActivity starts the native thread with its own argv. Rust's process
//! arguments are unrelated on Android. Only the fixed slots below are trusted.
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(any(feature = "native", test))]
mod boundary;

// Reuse the actual UI and playback loops, including their shutdown paths.
// Keep the desktop CLI private and never invoke it with intent arguments.
#[cfg(feature = "native")]
include!("../../../crates/desktop/src/main.rs");

#[cfg(feature = "native")]
const _: fn() -> Result<()> = main;

#[cfg(feature = "native")]
fn android(args: [&str; 3]) -> Result<()> {
    let window = Window::open(false)?;
    let home = window.home()?;
    fs::create_dir_all(&home)?;
    let mut ui = Ui::new(window);
    let mut console = Console::new(Library::open(&home)?);
    if let Some((address, mask)) = boundary::interface(args[1], args[2]) {
        console.network(address, mask);
    }
    if !args[0].is_empty() {
        let packed = boundary::link(args[0], artemis_client::launch_links::MAX_ARGV);
        if !packed.is_some_and(|args| console.launch_args(&args).is_ok()) {
            console.error("Open a valid launch link for a saved paired host.");
        }
    }
    run(&mut ui, &mut console)
}

/// Entry called synchronously by SDL_main in bridge.c.
///
/// # Safety
/// SDL supplies argc valid NUL-terminated strings, alive until this call returns.
#[cfg(feature = "native")]
#[no_mangle]
pub unsafe extern "C" fn artemis_android_main(
    argc: i32,
    argv: *const *const std::ffi::c_char,
) -> i32 {
    // Never pass arbitrary options or extras to the desktop argument parser.
    let mut args = [""; 3];
    if argc == 4 && !argv.is_null() {
        for (index, arg) in args.iter_mut().enumerate() {
            // SAFETY: argv[0] is the program name, followed by three SDL slots.
            let ptr = unsafe { *argv.add(index + 1) };
            if !ptr.is_null() {
                *arg = unsafe { std::ffi::CStr::from_ptr(ptr) }
                    .to_str()
                    .unwrap_or_default();
            }
        }
    }
    match android(args) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}
