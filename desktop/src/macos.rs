//! macOS presentation only. Never ask Finder to open or inspect an archived path.
use gpui_kit::{Hsla, Image, ImageFormat, Rgba};
use objc2::AnyThread;
use objc2_app_kit::{NSApplication, NSColor, NSColorSpace, NSImage, NSImageView, NSWorkspace};
use objc2_foundation::{MainThreadMarker, NSData, NSString};
use objc2_uniform_type_identifiers::UTType;
use std::{collections::HashMap, path::Path, sync::Arc};

// Cargo launches the binary without an app bundle to supply the Dock icon.
pub fn set_dock_icon() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let data = NSData::with_bytes(include_bytes!("../icons/icon.png"));
    if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
        let view = NSImageView::imageViewWithImage(&image, mtm);
        let tile = NSApplication::sharedApplication(mtm).dockTile();
        tile.setContentView(Some(&view));
        tile.display();
    }
}

pub fn accent() -> Option<Hsla> {
    MainThreadMarker::new()?;
    let color =
        NSColor::controlAccentColor().colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())?;
    Some(
        Rgba {
            r: color.redComponent() as f32,
            g: color.greenComponent() as f32,
            b: color.blueComponent() as f32,
            a: 1.,
        }
        .into(),
    )
}

#[derive(Default)]
pub struct FileIcons {
    by_extension: HashMap<String, Option<Arc<Image>>>,
}

impl FileIcons {
    pub fn clear(&mut self, cx: &mut gpui_kit::App) {
        for image in self.by_extension.drain().filter_map(|(_, image)| image) {
            image.remove_asset(cx);
        }
    }

    pub fn get(&mut self, row: &super::Row) -> Option<Arc<Image>> {
        MainThreadMarker::new()?;
        let mut key = if row.directory {
            "/".to_owned()
        } else {
            Path::new(&row.path)
                .extension()
                .and_then(|ext| ext.to_str())
                .filter(|ext| ext.len() <= 32)
                .unwrap_or_default()
                .to_ascii_lowercase()
        };
        // Bound system lookups and image memory even for an archive with
        // thousands of distinct, user-supplied suffixes.
        if self.by_extension.len() >= 64 && key != "/" && !self.by_extension.contains_key(&key) {
            key.clear();
        }
        self.by_extension
            .entry(key)
            .or_insert_with_key(|ext| {
                let kind = match ext.as_str() {
                    "/" => UTType::typeWithIdentifier(&NSString::from_str("public.folder")),
                    "" => None,
                    ext => UTType::typeWithFilenameExtension(&NSString::from_str(ext)),
                }
                .or_else(|| UTType::typeWithIdentifier(&NSString::from_str("public.data")))?;
                let image = NSWorkspace::sharedWorkspace().iconForContentType(&kind);
                // Encoding the whole NSImage also serializes every Retina size.
                // A single bitmap covers both list and inspector.
                let rep = image
                    .representations()
                    .iter()
                    .filter(|rep| {
                        (16..=256).contains(&rep.pixelsWide())
                            && rep.pixelsWide() == rep.pixelsHigh()
                    })
                    .max_by_key(|rep| rep.pixelsWide())?;
                let bitmap = NSImage::initWithSize(NSImage::alloc(), rep.size());
                bitmap.addRepresentation(&rep);
                let bytes = bitmap.TIFFRepresentation()?.to_vec();
                Some(Arc::new(Image::from_bytes(ImageFormat::Tiff, bytes)))
            })
            .clone()
    }
}
