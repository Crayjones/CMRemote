//! Asset source for the GPUI port: CMRemote's original images first, then
//! GPUI Kit's default assets (used only by components we do not restyle).
use gpui_kit::{AssetSource, Result, SharedString};
use std::borrow::Cow;

include!(concat!(env!("OUT_DIR"), "/files.rs"));

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = FILES.iter().find(|(name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut names: Vec<SharedString> =
            FILES.iter().filter(|(name, _)| name.starts_with(path)).map(|(name, _)| SharedString::from(*name)).collect();
        names.extend(gpui_kit::assets::Assets.list(path)?);
        Ok(names)
    }
}

/// Bytes of an embedded resource (`original/…`, `connection-icons/…`, `branding/…`).
pub fn bytes(path: &str) -> Option<&'static [u8]> {
    FILES.iter().find(|(name, _)| *name == path).map(|(_, bytes)| *bytes)
}

/// `original/<file>` for an mRemoteNG resource, as Qt's `:/original/` alias.
pub fn original(file: &str) -> SharedString {
    format!("original/{file}").into()
}

#[cfg(test)]
mod tests {
    #[test]
    fn embeds_the_curated_set() {
        let count = |prefix: &str| super::FILES.iter().filter(|(n, _)| n.starts_with(prefix)).count();
        assert_eq!(count("original/"), 47, "Resources/*.png and the Connection.ico alias");
        assert_eq!(count("connection-icons/"), 39, "Icons/*.ico");
        assert!(super::FILES.iter().any(|(n, _)| *n == "original/Connection.ico"));
        assert!(super::FILES.iter().any(|(n, _)| *n == "branding/cmremote-256.png"));
    }
}
