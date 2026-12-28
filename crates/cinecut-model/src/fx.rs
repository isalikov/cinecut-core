//! Values given to effects and drawings, and the files they name, as a project stores them. The
//! model only: what the values mean inside an effect is `cinecut_lang::fx`.

use crate::text::FontFile;
use crate::time::Time;
use serde::{Deserialize, Serialize};

/// A value given to an effect or a drawing. A time stays a time here (flicks); inside an effect it
/// is a number of seconds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "lowercase")]
pub enum FxValue {
    Time(Time),
    Number(f64),
    Text(String),
    Bool(bool),
    List(Vec<FxValue>),
    Image(ImageFile),
    Font(FontFile),
    /// A clip of the project, by name: a picture an effect shows (a clip parameter). Kept by name,
    /// so an edit of that clip changes what the effect shows.
    Clip(String),
    /// An object followed (`Project::follows`), by name: following it again changes what the
    /// effect reads.
    Follow(FollowArg),
}

/// A follow given to an effect: its name, the window it is smoothed over, and, in a render plan
/// only, the places of the frames of the clip the effect is on (never in a project file).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FollowArg {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smooth: Option<Time>,
    #[serde(skip)]
    pub places: Option<std::sync::Arc<crate::follow::FramePlaces>>,
}

impl FollowArg {
    pub fn new(name: impl Into<String>, smooth: Option<Time>) -> FollowArg {
        FollowArg {
            name: name.into(),
            smooth,
            places: None,
        }
    }
}

impl FxValue {
    /// The clip it names, when it is a clip.
    pub fn clip(&self) -> Option<&str> {
        match self {
            FxValue::Clip(id) => Some(id),
            _ => None,
        }
    }

    /// The follow it gives, when it is one.
    pub fn follow(&self) -> Option<&FollowArg> {
        match self {
            FxValue::Follow(f) => Some(f),
            _ => None,
        }
    }
}

/// A picture file, as it was when it was chosen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageFile {
    /// Canonical path of the file.
    pub path: String,
    /// Content fingerprint when it was chosen.
    pub fingerprint: String,
    /// Size in pixels.
    pub width: u32,
    pub height: u32,
    /// Drawn from a copy prepared upright and in sRGB, as the pixels it stores are not those
    /// (turned, a colour profile other than sRGB, 16 bits, ...; omitted when false, as recorded
    /// before 0.8.0).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prepared: bool,
}

/// A `.cube` LUT file, as it was when it was chosen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LutFile {
    /// Canonical path of the file.
    pub path: String,
    /// Content fingerprint when it was chosen.
    pub fingerprint: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_keep_their_kind_in_a_file() {
        let list = FxValue::List(vec![
            FxValue::Time(Time::from_millis(350)),
            FxValue::Number(0.5),
            FxValue::Text("REC".into()),
            FxValue::Bool(true),
            FxValue::Image(ImageFile {
                path: "/a/logo.png".into(),
                fingerprint: "ab".into(),
                width: 64,
                height: 32,
                prepared: false,
            }),
            FxValue::Font(FontFile {
                path: "/a/x.ttf".into(),
                fingerprint: "cd".into(),
                face: 0,
                name: "X Regular".into(),
            }),
        ]);
        let json = serde_json::to_string(&list).unwrap();
        assert_eq!(
            json,
            concat!(
                r#"{"type":"list","value":["#,
                r#"{"type":"time","value":246960000},"#,
                r#"{"type":"number","value":0.5},"#,
                r#"{"type":"text","value":"REC"},"#,
                r#"{"type":"bool","value":true},"#,
                r#"{"type":"image","value":{"path":"/a/logo.png","fingerprint":"ab","width":64,"height":32}},"#,
                r#"{"type":"font","value":{"path":"/a/x.ttf","fingerprint":"cd","name":"X Regular"}}"#,
                r#"]}"#
            )
        );
        assert_eq!(serde_json::from_str::<FxValue>(&json).unwrap(), list);
    }
}
