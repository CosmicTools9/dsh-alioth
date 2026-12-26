// AUTO-GENERATED — DO NOT EDIT.
// Source: Framework/frontend/components/src/components/ai/a2ui/alioth-catalog.v1.json
// Generator: Framework/frontend/components/scripts/gen-a2ui-catalog.ts

pub const ALIOTH_CATALOG_ID: &str = "https://alioth.studio/a2ui/catalogs/v1/catalog.json";
pub(crate) const PROTOCOL_VERSION: &str = "1.0";

pub(crate) const MESSAGES: [&str; 3] = ["createSurface", "updateDataModel", "updateComponents"];

pub(crate) const MAX_COMPONENTS: usize = 64;
pub(crate) const MAX_FIELDS: usize = 12;
pub(crate) const MAX_FIELD_KEY: usize = 128;
pub(crate) const MAX_STRING: usize = 4096;
pub(crate) const MAX_ACTION_STRING: usize = 256;
pub(crate) const MAX_ACTION_PARAMS_BYTES: usize = 8192;
pub(crate) const MAX_DATA_BYTES: usize = 65536;
pub(crate) const MAX_DATA_DEPTH: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActionContextKind {
    Path,
    Str,
    Object,
}

pub(crate) struct ActionSpec {
    pub name: &'static str,
    pub context: &'static [(&'static str, ActionContextKind)],
    pub required: &'static [&'static str],
}

#[rustfmt::skip]
pub(crate) const ACTIONS: [ActionSpec; 3] = [
    ActionSpec {
        name: "apply_form",
        context: &[("fields", ActionContextKind::Path)],
        required: &["fields"],
    },
    ActionSpec {
        name: "dismiss_form",
        context: &[],
        required: &[],
    },
    ActionSpec {
        name: "execute_action",
        context: &[
            ("action_id", ActionContextKind::Str),
            ("params", ActionContextKind::Object),
        ],
        required: &["action_id", "params"],
    },
];

#[derive(Debug, Clone, Copy)]
pub(crate) enum PropKind {
    Str,
    Boolean,
    Number,
    Ref,
    RefArray,
    Binding,
    Action,
    StringArray,
    NumberArray,
    ObjectArray,
    RecordArray(&'static [(&'static str, PropKind, bool)]),
    Enum(&'static [&'static str]),
}

pub(crate) struct ComponentSpec {
    pub name: &'static str,
    pub props: &'static [&'static str],
    pub required: &'static [&'static str],
    pub kinds: &'static [(&'static str, PropKind)],
}

#[rustfmt::skip]
pub(crate) const COMPONENTS: [ComponentSpec; 21] = [
    ComponentSpec {
        name: "AudioPlayer",
        props: &["url", "description"],
        required: &["url"],
        kinds: &[("url", PropKind::Str), ("description", PropKind::Str)],
    },
    ComponentSpec {
        name: "Button",
        props: &["child", "variant", "action"],
        required: &["child", "action"],
        kinds: &[
            ("child", PropKind::Ref),
            ("variant", PropKind::Enum(&["primary", "borderless"])),
            ("action", PropKind::Action),
        ],
    },
    ComponentSpec {
        name: "Card",
        props: &["child"],
        required: &["child"],
        kinds: &[("child", PropKind::Ref)],
    },
    ComponentSpec {
        name: "Chart",
        props: &["type", "title", "categories", "series"],
        required: &["type", "series"],
        kinds: &[
            ("type", PropKind::Enum(&["line", "bar", "area", "dot"])),
            ("title", PropKind::Str),
            ("categories", PropKind::StringArray),
            (
                "series",
                PropKind::RecordArray(&[
                    ("name", PropKind::Str, true),
                    ("data", PropKind::NumberArray, true),
                ]),
            ),
        ],
    },
    ComponentSpec {
        name: "CheckBox",
        props: &["label", "value"],
        required: &["label", "value"],
        kinds: &[("label", PropKind::Str), ("value", PropKind::Boolean)],
    },
    ComponentSpec {
        name: "ChoicePicker",
        props: &["label", "variant", "options", "value", "displayStyle", "filterable"],
        required: &["options", "value"],
        kinds: &[
            ("label", PropKind::Str),
            (
                "variant",
                PropKind::Enum(&["multipleSelection", "mutuallyExclusive"]),
            ),
            (
                "options",
                PropKind::RecordArray(&[
                    ("label", PropKind::Str, true),
                    ("value", PropKind::Str, true),
                ]),
            ),
            ("value", PropKind::StringArray),
            ("displayStyle", PropKind::Enum(&["checkbox", "chips"])),
            ("filterable", PropKind::Boolean),
        ],
    },
    ComponentSpec {
        name: "Column",
        props: &["children", "justify", "align"],
        required: &["children"],
        kinds: &[
            ("children", PropKind::RefArray),
            (
                "justify",
                PropKind::Enum(&["start", "center", "end", "spaceBetween"]),
            ),
            (
                "align",
                PropKind::Enum(&["start", "center", "end", "stretch"]),
            ),
        ],
    },
    ComponentSpec {
        name: "DataTable",
        props: &["title", "columns", "rows", "emptyText"],
        required: &["columns", "rows"],
        kinds: &[
            ("title", PropKind::Str),
            (
                "columns",
                PropKind::RecordArray(&[
                    ("key", PropKind::Str, true),
                    ("label", PropKind::Str, true),
                    ("align", PropKind::Enum(&["left", "center", "right"]), false),
                ]),
            ),
            ("rows", PropKind::ObjectArray),
            ("emptyText", PropKind::Str),
        ],
    },
    ComponentSpec {
        name: "DateTimeInput",
        props: &["label", "value", "enableDate", "enableTime", "min", "max"],
        required: &["value"],
        kinds: &[
            ("label", PropKind::Str),
            ("value", PropKind::Str),
            ("enableDate", PropKind::Boolean),
            ("enableTime", PropKind::Boolean),
            ("min", PropKind::Str),
            ("max", PropKind::Str),
        ],
    },
    ComponentSpec {
        name: "Divider",
        props: &["axis"],
        required: &[],
        kinds: &[("axis", PropKind::Enum(&["horizontal", "vertical"]))],
    },
    ComponentSpec {
        name: "Icon",
        props: &["name"],
        required: &["name"],
        kinds: &[("name", PropKind::Str)],
    },
    ComponentSpec {
        name: "Image",
        props: &["url", "description", "fit", "variant"],
        required: &["url"],
        kinds: &[
            ("url", PropKind::Str),
            ("description", PropKind::Str),
            (
                "fit",
                PropKind::Enum(&["contain", "cover", "fill", "none", "scaleDown"]),
            ),
            (
                "variant",
                PropKind::Enum(&["icon", "avatar", "smallFeature", "mediumFeature", "largeFeature", "header"]),
            ),
        ],
    },
    ComponentSpec {
        name: "List",
        props: &["children", "direction", "align"],
        required: &["children"],
        kinds: &[
            ("children", PropKind::RefArray),
            (
                "direction",
                PropKind::Enum(&["vertical", "horizontal"]),
            ),
            (
                "align",
                PropKind::Enum(&["start", "center", "end", "stretch"]),
            ),
        ],
    },
    ComponentSpec {
        name: "Modal",
        props: &["trigger", "content"],
        required: &["trigger", "content"],
        kinds: &[("trigger", PropKind::Ref), ("content", PropKind::Ref)],
    },
    ComponentSpec {
        name: "Row",
        props: &["children", "justify", "align"],
        required: &["children"],
        kinds: &[
            ("children", PropKind::RefArray),
            (
                "justify",
                PropKind::Enum(&["start", "center", "end", "spaceBetween"]),
            ),
            (
                "align",
                PropKind::Enum(&["start", "center", "end", "stretch"]),
            ),
        ],
    },
    ComponentSpec {
        name: "Slider",
        props: &["label", "min", "max", "value", "steps"],
        required: &["max", "value"],
        kinds: &[
            ("label", PropKind::Str),
            ("min", PropKind::Number),
            ("max", PropKind::Number),
            ("value", PropKind::Number),
            ("steps", PropKind::Number),
        ],
    },
    ComponentSpec {
        name: "StatCard",
        props: &["label", "value", "unit", "change", "trend"],
        required: &["label", "value"],
        kinds: &[
            ("label", PropKind::Str),
            ("value", PropKind::Str),
            ("unit", PropKind::Str),
            ("change", PropKind::Str),
            ("trend", PropKind::Enum(&["up", "down", "flat"])),
        ],
    },
    ComponentSpec {
        name: "Tabs",
        props: &["tabs"],
        required: &["tabs"],
        kinds: &[
            (
                "tabs",
                PropKind::RecordArray(&[
                    ("title", PropKind::Str, true),
                    ("child", PropKind::Ref, true),
                ]),
            ),
        ],
    },
    ComponentSpec {
        name: "Text",
        props: &["text", "variant"],
        required: &["text"],
        kinds: &[
            ("text", PropKind::Str),
            ("variant", PropKind::Enum(&["caption", "body"])),
        ],
    },
    ComponentSpec {
        name: "TextField",
        props: &["label", "value", "placeholder"],
        required: &["label", "value"],
        kinds: &[
            ("label", PropKind::Str),
            ("value", PropKind::Binding),
            ("placeholder", PropKind::Str),
        ],
    },
    ComponentSpec {
        name: "Video",
        props: &["url", "posterUrl"],
        required: &["url"],
        kinds: &[("url", PropKind::Str), ("posterUrl", PropKind::Str)],
    },
];
