//! Everything Umber asks of Android itself.
//!
//! The other half is `packaging/android/app/src/main/java/.../UmberActivity.java`,
//! and the names and signatures called here are that file's methods. The
//! compiler checks neither against the other, so `packaging/android/check.sh`
//! does: both are small, and neither should grow.
//!
//! ## Two threads, and why a picker pumps events
//!
//! Umber runs on a thread of its own beside Java's interface thread, and the
//! interface thread *waits* for it: `onPause`, `onStop` and the surface being
//! taken away each block until this thread has read the event out of its queue.
//! A picker is another activity, so showing one pauses this one. A call that
//! simply slept until an answer came would therefore be a deadlock, which
//! Android ends by killing the application. So [`wait_for_result`] reads the
//! queue while it waits.
//!
//! winit never sees the events read there. It does not need to: what it keeps
//! from them is whether the activity is running, which is the same before and
//! after a picker, and whether there is a window, which `app.rs` asks
//! [`window_id`] about rather than trusting an event to have arrived.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use jni::objects::{Global, JObject, JString};
use jni::{Env, JValue, JavaVM, jni_sig, jni_str};
use winit::platform::android::activity::{AndroidApp, InputStatus, MainEvent, PollEvent};

static APP: OnceLock<AndroidApp> = OnceLock::new();

/// How often a waiting picker asks whether its answer has come.
const PICKER_POLL: Duration = Duration::from_millis(30);

/// Keep the activity, and point everything that looks for a home directory at
/// Umber's own storage.
///
/// Call before anything else in `android_main`. `directories` reads the XDG
/// variables on Android and answers "no home directory" where there are none,
/// which is no preferences, no brush library and no autosave.
pub fn init(app: AndroidApp) {
    if let Some(files) = app.internal_data_path() {
        let vars = [
            ("HOME", files.clone()),
            ("XDG_CONFIG_HOME", files.join("config")),
            ("XDG_DATA_HOME", files.join("data")),
            ("XDG_CACHE_HOME", files.join("cache")),
            ("TMPDIR", files.join("cache")),
        ];
        for (name, path) in vars {
            if let Err(e) = std::fs::create_dir_all(&path) {
                log::error!("could not create {}: {e}", path.display());
            }
            // SAFETY: the process has no other Rust thread yet. This is the
            // first thing `android_main` does.
            unsafe { std::env::set_var(name, path) };
        }
    } else {
        log::error!("Android named no storage for Umber; nothing will be remembered");
    }
    let _ = APP.set(app);
}

/// Call into the activity, with whatever Java threw logged and turned into a
/// `None`.
fn with_activity<T>(
    what: &str,
    call: impl FnOnce(&mut Env<'_>, &JObject<'_>) -> jni::errors::Result<T>,
) -> Option<T> {
    let app = APP.get()?;
    // SAFETY: android-activity keeps the VM pointer valid for the life of the
    // process.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let answer = vm.attach_current_thread(|env| {
        let raw = app.activity_as_ptr() as jni::sys::jobject;
        // SAFETY: a global reference android-activity owns, and which outlives
        // this call.
        let activity = unsafe { env.as_cast_raw::<Global<JObject>>(&raw)? };
        call(env, activity.as_ref())
    });
    match answer {
        Ok(value) => Some(value),
        Err(e) => {
            log::error!("{what} failed: {e}");
            None
        }
    }
}

/// A call answering a string, where Java's `null` is `None`.
fn string_call(
    what: &str,
    call: impl for<'e> FnOnce(&mut Env<'e>, &JObject<'_>) -> jni::errors::Result<JObject<'e>>,
) -> Option<String> {
    with_activity(what, |env, activity| {
        let object = call(env, activity)?;
        if object.is_null() {
            return Ok(None);
        }
        let text = env.cast_local::<JString>(object)?;
        text.try_to_string(env).map(Some)
    })
    .flatten()
}

/// Which native window there is, as a number to compare and never to use.
///
/// `None` while Android has taken it away. `app.rs` holds a surface made for
/// one of these, and a surface outlives its window by holding a reference to
/// it, so an address cannot come round again while a surface still names it.
pub fn window_id() -> Option<usize> {
    APP.get()?
        .native_window()
        .map(|w| w.ptr().as_ptr() as usize)
}

/// Read the event queue until the picker just opened has an answer.
///
/// Java answers `null` while there is none, an empty string for "cancelled",
/// and otherwise one local path per line.
fn wait_for_result() -> Option<Vec<PathBuf>> {
    let app = APP.get()?;
    let mut destroyed = false;
    loop {
        app.poll_events(Some(PICKER_POLL), |event| match event {
            PollEvent::Main(MainEvent::Destroy) => destroyed = true,
            // The queue is taken off the looper until it is read, and Android
            // calls an application that leaves one unread "not responding".
            PollEvent::Main(MainEvent::InputAvailable) => swallow_input(app),
            _ => {}
        });
        if destroyed {
            return None;
        }
        let answer = string_call("asking for a picked file", |env, activity| {
            env.call_method(
                activity,
                jni_str!("takeResult"),
                jni_sig!("()Ljava/lang/String;"),
                &[],
            )?
            .l()
        });
        if let Some(answer) = answer {
            let paths: Vec<PathBuf> = answer
                .lines()
                .filter(|l| !l.is_empty())
                .map(PathBuf::from)
                .collect();
            return (!paths.is_empty()).then_some(paths);
        }
    }
}

/// Throw away whatever was pressed while a picker was up. Handled rather than
/// not: an unhandled Back would go on to close the activity.
fn swallow_input(app: &AndroidApp) {
    if let Ok(mut events) = app.input_events_iter() {
        while events.next(|_| InputStatus::Handled) {}
    }
}

/// Ask for one file or several. The paths are copies in Umber's own storage.
pub fn pick(mime: &str, several: bool) -> Option<Vec<PathBuf>> {
    with_activity("opening a file picker", |env, activity| {
        let mime = env.new_string(mime)?;
        env.call_method(
            activity,
            jni_str!("pickFiles"),
            jni_sig!("(Ljava/lang/String;Z)V"),
            &[JValue::Object(&mime), JValue::Bool(several)],
        )?;
        Ok(())
    })?;
    wait_for_result()
}

/// Ask where a new file should go. What comes back is a path in Umber's own
/// storage ending in one of `extensions`, which [`deliver`] copies out.
pub fn create(name: &str, mime: &str, extensions: &[String]) -> Option<PathBuf> {
    let extensions = extensions.join(",");
    with_activity("opening a save picker", |env, activity| {
        let name = env.new_string(name)?;
        let mime = env.new_string(mime)?;
        let extensions = env.new_string(&extensions)?;
        env.call_method(
            activity,
            jni_str!("createFile"),
            jni_sig!("(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V"),
            &[
                JValue::Object(&name),
                JValue::Object(&mime),
                JValue::Object(&extensions),
            ],
        )?;
        Ok(())
    })?;
    wait_for_result()?.into_iter().next()
}

/// One argument in, and an empty string out for "it worked".
fn ask(what: &str, method: &'static jni::strings::JNIStr, argument: &str) -> Result<(), String> {
    let answer = string_call(what, |env, activity| {
        let argument = env.new_string(argument)?;
        env.call_method(
            activity,
            method,
            jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"),
            &[JValue::Object(&argument)],
        )?
        .l()
    });
    match answer {
        Some(error) if error.is_empty() => Ok(()),
        Some(error) => Err(error),
        None => Err("Android did not answer".to_owned()),
    }
}

/// See [`crate::filedialog::deliver`]. Safe on any thread: the autosave's
/// writer calls it too.
pub fn deliver(path: &Path) -> Result<(), String> {
    ask(
        "copying a file out",
        jni_str!("deliver"),
        &path.to_string_lossy(),
    )
}

/// Show an address in the browser.
pub fn open_url(url: &str) -> Result<(), String> {
    ask("opening a link", jni_str!("openUrl"), url)
}

/// Put words on the system's clipboard.
///
/// egui's own copy has no clipboard to reach here and keeps them in this
/// process, where no other application can paste them from.
pub fn copy_text(text: &str) -> Result<(), String> {
    ask("copying text", jni_str!("copyText"), text)
}

/// Hand a downloaded package to Android's own installer, which asks the artist.
pub fn install_apk(path: &Path) -> Result<(), String> {
    ask(
        "handing over the update",
        jni_str!("installApk"),
        &path.to_string_lossy(),
    )
}
