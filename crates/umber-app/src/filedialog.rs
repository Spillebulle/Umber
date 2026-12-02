//! The one door to a file picker.
//!
//! On a desktop it is `rfd`, unchanged. Android has no window `rfd` could open
//! and no paths it could answer with: its picker is another application, and
//! what comes back is a `content://` address that only a `ContentResolver` can
//! read. So there the same builder is spelled over `crate::android`, which
//! copies what was picked into Umber's own storage and answers with **that**
//! path, and remembers which address the copy stands for.
//!
//! The two consequences every caller has to know are both here:
//!
//! * A picker blocks, on both. Nothing on the drawing path may reach one.
//! * **A file written to a path a save dialog answered with has to be
//!   [`deliver`]ed.** On a desktop the file is already where the artist asked
//!   for it and that is nothing at all. On Android the artist's own file is
//!   still empty until the copy has gone out to it, so a save that forgot this
//!   would report success over a file holding nothing.

use std::path::Path;

#[cfg(not(target_os = "android"))]
pub use rfd::FileDialog;

#[cfg(target_os = "android")]
pub use picker::FileDialog;

/// Ask for a folder. Android's picker does not answer with one that can be
/// read as a path, so nothing that asks is drawn there.
pub fn pick_folder(title: &str) -> Option<std::path::PathBuf> {
    #[cfg(target_os = "android")]
    {
        log::error!("no folder picker for {title}");
        None
    }
    #[cfg(not(target_os = "android"))]
    FileDialog::new().set_title(title).pick_folder()
}

/// Put a file written to a picked path where the artist asked for it.
///
/// Called after the write has landed and before anything is told it worked. A
/// path nothing was picked for is already in its place and is left alone.
pub fn deliver(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "android")]
    return crate::android::deliver(path);
    #[cfg(not(target_os = "android"))]
    {
        let _ = path;
        Ok(())
    }
}

/// A path as the interface shows it.
///
/// On Android that is the file's name alone: the path is a copy in Umber's own
/// storage, which is nowhere the artist put anything and nowhere they can go.
pub fn shown(path: &Path) -> String {
    match path.file_name() {
        Some(name) if cfg!(target_os = "android") => name.to_string_lossy().into_owned(),
        _ => path.display().to_string(),
    }
}

/// A folder Umber keeps something in, as the interface shows it. Android's are
/// Umber's own, and nobody else can open them.
pub fn shown_folder(path: &Path) -> String {
    if cfg!(target_os = "android") {
        "Umber's own storage".to_owned()
    } else {
        path.display().to_string()
    }
}

/// What a picker is asked to show for a set of extensions.
///
/// Android filters on a MIME type and knows none for `.ora`, `.kra`, `.clip` or
/// any brush format, and a type it does not know greys the very file somebody
/// came for. So it is everything, except where every extension is a picture:
/// there the type is known, and asking for it is what makes the picker offer
/// the gallery.
#[cfg(any(target_os = "android", test))]
fn open_type(extensions: &[String]) -> &'static str {
    let picture = |e: &String| {
        matches!(
            e.as_str(),
            "png" | "jpg" | "jpeg" | "tif" | "tiff" | "gif" | "bmp"
        )
    };
    if !extensions.is_empty() && extensions.iter().all(picture) {
        "image/*"
    } else {
        "*/*"
    }
}

/// What a file about to be created is called to the provider holding it.
///
/// Only types a provider is sure to agree with the extension about. Anything
/// else is a byte stream, because a provider that does not recognise a pairing
/// appends an extension of its own and `sketch.ora` becomes `sketch.ora.zip`.
#[cfg(any(target_os = "android", test))]
fn create_type(extensions: &[String]) -> &'static str {
    match extensions.first().map(String::as_str) {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("bmp") => "image/bmp",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

#[cfg(target_os = "android")]
mod picker {
    use std::path::PathBuf;

    /// `rfd::FileDialog`'s builder, as far as Umber uses it.
    #[derive(Default)]
    pub struct FileDialog {
        name: String,
        /// Every filter's extensions, in the order they were added. The first
        /// is the one a save is given where the artist typed none.
        extensions: Vec<String>,
    }

    impl FileDialog {
        pub fn new() -> Self {
            Self::default()
        }

        /// Android's picker has no title of its own to set.
        pub fn set_title(self, _title: impl Into<String>) -> Self {
            self
        }

        pub fn add_filter(mut self, _name: impl Into<String>, ext: &[impl ToString]) -> Self {
            // `*` is "All files", which every picker here offers last beside a
            // real list. It says nothing about what is wanted.
            self.extensions.extend(
                ext.iter()
                    .map(|e| e.to_string().to_ascii_lowercase())
                    .filter(|e| e != "*"),
            );
            self
        }

        pub fn set_file_name(mut self, name: impl Into<String>) -> Self {
            self.name = name.into();
            self
        }

        pub fn pick_file(self) -> Option<PathBuf> {
            self.open(false)?.into_iter().next()
        }

        pub fn pick_files(self) -> Option<Vec<PathBuf>> {
            self.open(true)
        }

        fn open(self, several: bool) -> Option<Vec<PathBuf>> {
            crate::android::pick(super::open_type(&self.extensions), several)
        }

        pub fn save_file(self) -> Option<PathBuf> {
            crate::android::create(
                &self.name,
                super::create_type(&self.extensions),
                &self.extensions,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn exts(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    /// Every source file of this crate but this one, with its text.
    fn sources() -> Vec<(PathBuf, String)> {
        let mut stack = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
        let mut out = Vec::new();
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(dir).expect("the source directory") {
                let path = entry.expect("an entry").path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs")
                    && path.file_name().is_some_and(|n| n != "filedialog.rs")
                {
                    let text = std::fs::read_to_string(&path).expect("a source file");
                    out.push((path, text));
                }
            }
        }
        out
    }

    #[test]
    fn only_a_picker_for_pictures_alone_asks_for_pictures() {
        assert_eq!(open_type(&exts(&["png", "jpeg"])), "image/*");
        // Umber's own list holds a .png beside formats Android has no type for.
        assert_eq!(open_type(&exts(&["ora", "png"])), "*/*");
        assert_eq!(open_type(&exts(&["abr"])), "*/*");
        assert_eq!(open_type(&[]), "*/*");
    }

    /// Every document and library format goes out as a byte stream, so no
    /// provider adds an extension to it.
    #[test]
    fn a_format_android_does_not_know_is_a_byte_stream() {
        for e in ["ora", "gpl", "umbertheme", "umberkeys", "tga"] {
            assert_eq!(create_type(&exts(&[e])), "application/octet-stream");
        }
        assert_eq!(create_type(&exts(&["jpg", "jpeg"])), "image/jpeg");
        assert_eq!(create_type(&exts(&["png"])), "image/png");
    }

    /// Where nothing was picked the file is already in its place, which is
    /// every file on a desktop.
    #[test]
    fn a_path_nobody_picked_needs_no_delivery() {
        assert_eq!(deliver(Path::new("/somewhere/sketch.ora")), Ok(()));
    }

    /// **Every picker in the interface goes through this module**, which is
    /// what makes "Android has one" a property of one file rather than of
    /// fourteen call sites.
    #[test]
    fn nothing_reaches_past_this_module_to_rfd() {
        let needle = concat!("rfd", "::");
        for (path, text) in sources() {
            assert!(!text.contains(needle), "{} uses {needle}", path.display());
        }
    }

    /// **Every save dialog is followed by a [`deliver`]**, counted per file.
    ///
    /// A count and not a proof: it cannot see that the delivery is of the right
    /// path. What it catches is the save added later by somebody on a desktop,
    /// where leaving it out changes nothing at all.
    #[test]
    fn every_save_dialog_has_a_delivery() {
        let mut found = 0;
        for (path, text) in sources() {
            let saves = text.matches(".save_file()").count();
            let delivered = text.matches("filedialog::deliver(").count();
            assert!(
                delivered >= saves,
                "{} saves {saves} times and delivers {delivered}",
                path.display()
            );
            found += saves;
        }
        assert!(found >= 6, "only {found} save dialogs were found");
    }
}
