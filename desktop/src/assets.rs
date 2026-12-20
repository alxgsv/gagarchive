//! Icons outside GPUI Kit's default bundle. A missing SVG draws nothing and
//! reports no error, so list every extra icon the views use here.
use gpui_kit::{
    AssetSource, Result, SharedString,
    assets::{Assets, icon_assets},
};
use std::borrow::Cow;

icon_assets!(
    ExtraIcons,
    [
        Archive,
        Bookmark,
        Cloud,
        CloudDownload,
        CloudUpload,
        KeyRound,
        ListTodo,
        SquareCheck
    ]
);

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match ExtraIcons.load(path)? {
            Some(icon) => Ok(Some(icon)),
            None => Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::assets::IconName;

    #[test]
    fn every_icon_in_the_views_is_bundled() {
        let views = [
            include_str!("view.rs"),
            include_str!("view/locations.rs"),
            include_str!("view/restore.rs"),
            include_str!("view/setup.rs"),
            include_str!("view/style.rs"),
        ]
        .concat();
        let used: Vec<_> = views
            .split("IconName::")
            .skip(1)
            .map(|rest| {
                rest.split(|c: char| !c.is_ascii_alphanumeric())
                    .next()
                    .unwrap()
            })
            .collect();
        assert!(used.contains(&"Archive"));
        for icon in IconName::ALL {
            if used.contains(&format!("{icon:?}").as_str()) {
                let path = icon.path();
                assert!(AppAssets.load(&path).unwrap().is_some(), "{path}");
            }
        }
    }
}
