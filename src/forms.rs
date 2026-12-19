//! Form fields: reading them from a page, setting their values in a
//! poppler document (which then draws them as they will be saved), and
//! filling them into a copy of the file for saving.
//!
//! Fields are named by their page and poppler's id for them, which is the
//! same in every poppler document of the same file.

use crate::rules::Rule;
use gtk::glib;
use gtk::glib::translate::{FromGlibPtrNone, ToGlibPtr};
use poppler::ffi;
use poppler::{FormButtonType, FormChoiceType, FormField, FormFieldType, FormTextType};

/// A value to give a field.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Text(String),
    /// A checkbox ticked, or a radio button chosen.
    On(bool),
    /// The items chosen from a list, by index.
    Chosen(Vec<i32>),
    /// Text typed into an editable choice.
    ChoiceText(String),
}

/// What kind of field it is, and what it holds.
#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Text {
        multiline: bool,
        password: bool,
        /// At most this many characters, if limited.
        max_len: Option<i32>,
        text: String,
        /// What the form expects in it.
        rule: Rule,
    },
    Check {
        radio: bool,
        on: bool,
    },
    Choice {
        items: Vec<String>,
        chosen: Vec<i32>,
        /// A drop-down list (a combo box), rather than a list box.
        combo: bool,
        /// Text may be typed in, besides choosing.
        editable: bool,
        multiple: bool,
        text: String,
    },
    /// Push buttons and signatures: nothing to fill in.
    Other,
}

/// A field on a page.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub id: i32,
    /// The area, in unrotated page points with a top-left origin:
    /// `[x1, y1, x2, y2]`.
    pub area: [f64; 4],
    pub kind: Kind,
    /// What the form calls it, for tooltips.
    pub label: Option<String>,
    pub read_only: bool,
}

impl Field {
    /// Whether it can be filled in.
    pub fn fillable(&self) -> bool {
        !self.read_only && self.kind != Kind::Other
    }

    pub fn contains(&self, (x, y): (f64, f64)) -> bool {
        let [x1, y1, x2, y2] = self.area;
        (x1..=x2).contains(&x) && (y1..=y2).contains(&y)
    }
}

fn text(value: Option<glib::GString>) -> String {
    value.map(|s| s.to_string()).unwrap_or_default()
}

/// The script of one of the field's additional actions, if it has one: it
/// is read, never run.
fn script(field: &FormField, which: ffi::PopplerAdditionalActionType) -> Option<String> {
    // SAFETY: the action belongs to the field, which outlives this call.
    unsafe {
        let action = ffi::poppler_form_field_get_additional_action(field.to_glib_none().0, which);
        if action.is_null() || (*action).type_ != ffi::POPPLER_ACTION_JAVASCRIPT {
            return None;
        }
        let script = (*action).javascript.script;
        (!script.is_null()).then(|| {
            std::ffi::CStr::from_ptr(script)
                .to_string_lossy()
                .into_owned()
        })
    }
}

fn kind(field: &FormField) -> Kind {
    match field.field_type() {
        FormFieldType::Text => Kind::Text {
            multiline: field.text_get_text_type() == FormTextType::Multiline,
            password: field.text_is_password(),
            max_len: Some(field.text_get_max_len()).filter(|&n| n > 0),
            text: text(field.text_get_text()),
            rule: Rule::from_scripts(
                script(field, ffi::POPPLER_ADDITIONAL_ACTION_FIELD_MODIFIED).as_deref(),
                script(field, ffi::POPPLER_ADDITIONAL_ACTION_FORMAT_FIELD).as_deref(),
                script(field, ffi::POPPLER_ADDITIONAL_ACTION_VALIDATE_FIELD).as_deref(),
            ),
        },
        FormFieldType::Button => match field.button_get_button_type() {
            FormButtonType::Check => Kind::Check {
                radio: false,
                on: field.button_get_state(),
            },
            FormButtonType::Radio => Kind::Check {
                radio: true,
                on: field.button_get_state(),
            },
            _ => Kind::Other,
        },
        FormFieldType::Choice => {
            let n = field.choice_get_n_items();
            Kind::Choice {
                items: (0..n).map(|i| text(field.choice_get_item(i))).collect(),
                chosen: (0..n)
                    .filter(|&i| field.choice_is_item_selected(i))
                    .collect(),
                combo: field.choice_get_choice_type() == FormChoiceType::Combo,
                editable: field.choice_is_editable(),
                multiple: field.choice_can_select_multiple(),
                text: text(field.choice_get_text()),
            }
        }
        _ => Kind::Other,
    }
}

/// The fields of `page` with their poppler objects, in its order.
fn mapping(page: &poppler::Page) -> Vec<([f64; 4], FormField)> {
    let (_, height) = page.size();
    let mut fields = Vec::new();
    // SAFETY: the list and its mappings are freed once read; each field is
    // taken with a reference of its own.
    unsafe {
        let list = ffi::poppler_page_get_form_field_mapping(page.to_glib_none().0);
        let mut node = list;
        while !node.is_null() {
            let mapping = (*node).data as *const ffi::PopplerFormFieldMapping;
            if !mapping.is_null() && !(*mapping).field.is_null() {
                let r = (*mapping).area;
                // Poppler measures from the bottom left.
                let area = [r.x1, height - r.y2, r.x2, height - r.y1];
                fields.push((area, FormField::from_glib_none((*mapping).field)));
            }
            node = (*node).next;
        }
        ffi::poppler_page_free_form_field_mapping(list);
    }
    // In the order of the page (poppler lists them backwards).
    fields.sort_by_key(|(_, field)| field.id());
    fields
}

/// The fields of `page`.
pub fn fields(page: &poppler::Page) -> Vec<Field> {
    mapping(page)
        .into_iter()
        .map(|(area, field)| Field {
            id: field.id(),
            area,
            kind: kind(&field),
            label: field
                .alternate_ui_name()
                .or_else(|| field.partial_name())
                .map(|s| s.to_string())
                .filter(|s| !s.trim().is_empty()),
            read_only: field.is_read_only(),
        })
        .collect()
}

/// The value field `id` of `page` holds, as `set` would give it.
pub fn value(page: &poppler::Page, id: i32) -> Option<Value> {
    let field = fields(page).into_iter().find(|f| f.id == id)?;
    match field.kind {
        Kind::Text { text, .. } => Some(Value::Text(text)),
        Kind::Check { on, .. } => Some(Value::On(on)),
        Kind::Choice {
            chosen,
            editable,
            text,
            ..
        } => Some(if editable && chosen.is_empty() {
            Value::ChoiceText(text)
        } else {
            Value::Chosen(chosen)
        }),
        Kind::Other => None,
    }
}

/// Give field `id` of `page` its `value`. Returns whether it is there and
/// takes such a value.
pub fn set(page: &poppler::Page, id: i32, value: &Value) -> bool {
    let Some((_, field)) = mapping(page).into_iter().find(|(_, f)| f.id() == id) else {
        return false;
    };
    match (field.field_type(), value) {
        (FormFieldType::Text, Value::Text(text)) => field.text_set_text(text),
        (FormFieldType::Button, Value::On(on)) => field.button_set_state(*on),
        (FormFieldType::Choice, Value::Chosen(chosen)) => {
            field.choice_unselect_all();
            for &i in chosen {
                field.choice_select_item(i);
            }
        }
        (FormFieldType::Choice, Value::ChoiceText(text)) => {
            field.choice_unselect_all();
            field.choice_set_text(text);
        }
        _ => return false,
    }
    true
}

/// Give fields their values in `document`: `(page index, id, value)`.
pub fn set_all(document: &poppler::Document, values: &[(i32, i32, Value)]) {
    for (index, id, value) in values {
        if let Some(page) = crate::page::poppler_page(document, *index) {
            set(&page, *id, value);
        }
    }
}

/// The PDF `bytes` with `values` filled in, as poppler writes them: an
/// update appended to the file, encrypted like it, signatures kept.
pub fn fill(
    bytes: Vec<u8>,
    password: Option<&str>,
    values: &[(i32, i32, Value)],
) -> Result<Vec<u8>, String> {
    if values.is_empty() {
        return Ok(bytes);
    }
    let document = poppler::Document::from_bytes(&glib::Bytes::from_owned(bytes), password)
        .map_err(|e| e.message().to_owned())?;
    set_all(&document, values);

    // Written to a file of our own, readable only by us, then read back.
    let folder = glib::user_runtime_dir();
    let folder = if folder.is_dir() {
        folder
    } else {
        std::env::temp_dir()
    };
    let path = folder.join(format!(
        "makula-{}-{}.pdf",
        std::process::id(),
        glib::random_int()
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&path).map_err(|e| e.to_string())?;
    let result = glib::filename_to_uri(&path, None)
        .map_err(|e| e.message().to_owned())
        .and_then(|uri| document.save(&uri).map_err(|e| e.message().to_owned()))
        .and_then(|()| std::fs::read(&path).map_err(|e| e.to_string()));
    let _ = std::fs::remove_file(&path);
    result
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use lopdf::{Object, ObjectId, Stream, dictionary};

    /// One page with a text field "name", a checkbox "agree", a radio
    /// group "size" (S, M), a combo box "color" (red, green, blue) and a
    /// text field "amount" for a number from 1 to 100.
    pub(crate) fn pdf() -> Vec<u8> {
        let mut doc = lopdf::Document::with_version("1.7");
        let pages = doc.new_object_id();
        let page = doc.new_object_id();
        let empty = |doc: &mut lopdf::Document| {
            doc.add_object(Stream::new(
                dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 20.into(), 20.into()] },
                Vec::new(),
            ))
        };
        let rect = |x: i64, y: i64, w: i64, h: i64| {
            Object::Array(vec![x.into(), y.into(), (x + w).into(), (y + h).into()])
        };
        let widget = |extra: lopdf::Dictionary| {
            let mut d = dictionary! { "Type" => "Annot", "Subtype" => "Widget", "P" => page };
            d.extend(&extra);
            d
        };
        let name = doc.add_object(widget(dictionary! {
            "FT" => "Tx", "T" => Object::string_literal("name"),
            "TU" => Object::string_literal("Your name"),
            "Rect" => rect(20, 700, 200, 20), "DA" => Object::string_literal("/Helv 12 Tf 0 g"),
        }));
        let (yes, off) = (empty(&mut doc), empty(&mut doc));
        let agree = doc.add_object(widget(dictionary! {
            "FT" => "Btn", "T" => Object::string_literal("agree"), "V" => "Off", "AS" => "Off",
            "Rect" => rect(20, 660, 20, 20),
            "AP" => dictionary! { "N" => dictionary! { "Yes" => yes, "Off" => off } },
        }));
        let size = doc.new_object_id();
        let kids: Vec<ObjectId> = ["S", "M"]
            .iter()
            .enumerate()
            .map(|(i, state)| {
                let (on, off) = (empty(&mut doc), empty(&mut doc));
                doc.add_object(widget(dictionary! {
                    "Parent" => size, "AS" => "Off",
                    "Rect" => rect(20 + 40 * i as i64, 620, 20, 20),
                    "AP" => dictionary! { "N" => dictionary! { *state => on, "Off" => off } },
                }))
            })
            .collect();
        doc.objects.insert(
            size,
            dictionary! {
                "FT" => "Btn", "Ff" => 1 << 15, "T" => Object::string_literal("size"), "V" => "Off",
                "Kids" => kids.iter().map(|&k| k.into()).collect::<Vec<Object>>(),
            }
            .into(),
        );
        let color = doc.add_object(widget(dictionary! {
            "FT" => "Ch", "Ff" => 1 << 17, "T" => Object::string_literal("color"),
            "Opt" => vec![Object::string_literal("red"), Object::string_literal("green"), Object::string_literal("blue")],
            "Rect" => rect(20, 580, 100, 20), "DA" => Object::string_literal("/Helv 12 Tf 0 g"),
        }));
        let js = |script: &str| dictionary! { "S" => "JavaScript", "JS" => Object::string_literal(script) };
        let amount = doc.add_object(widget(dictionary! {
            "FT" => "Tx", "T" => Object::string_literal("amount"),
            "Rect" => rect(20, 540, 100, 20), "DA" => Object::string_literal("/Helv 12 Tf 0 g"),
            "AA" => dictionary! {
                "K" => js("AFNumber_Keystroke(0, 1, 0, 0, \"\", true);"),
                "F" => js("AFNumber_Format(0, 1, 0, 0, \"\", true);"),
                "V" => js("AFRange_Validate(true, 1, true, 100);"),
            },
        }));
        let mut annots: Vec<Object> = vec![name.into(), agree.into()];
        annots.extend(kids.iter().map(|&k| Object::from(k)));
        annots.push(color.into());
        annots.push(amount.into());
        doc.objects.insert(
            page,
            dictionary! {
                "Type" => "Page", "Parent" => pages, "Annots" => annots,
                "MediaBox" => vec![0.into(), 0.into(), 300.into(), 800.into()],
            }
            .into(),
        );
        doc.objects.insert(
            pages,
            dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()] }.into(),
        );
        let helv = doc.add_object(
            dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" },
        );
        let catalog = doc.add_object(dictionary! {
            "Type" => "Catalog", "Pages" => pages,
            "AcroForm" => dictionary! {
                "Fields" => vec![name.into(), agree.into(), size.into(), color.into(), amount.into()],
                "DA" => Object::string_literal("/Helv 12 Tf 0 g"),
                "DR" => dictionary! { "Font" => dictionary! { "Helv" => helv } },
            },
        });
        doc.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    fn open(bytes: Vec<u8>) -> poppler::Document {
        poppler::Document::from_bytes(&glib::Bytes::from_owned(bytes), None).unwrap()
    }

    #[test]
    fn reads_the_fields_of_a_page() {
        let doc = open(pdf());
        let page = doc.page(0).unwrap();
        let fields = fields(&page);
        let kinds: Vec<&Kind> = fields.iter().map(|f| &f.kind).collect();
        assert_eq!(fields.len(), 6);
        assert!(
            matches!(kinds[0], Kind::Text { text, multiline: false, rule, .. } if text.is_empty() && rule.is_empty())
        );
        assert_eq!(
            kinds[1],
            &Kind::Check {
                radio: false,
                on: false
            }
        );
        assert_eq!(
            kinds[2],
            &Kind::Check {
                radio: true,
                on: false
            }
        );
        assert!(
            matches!(kinds[4], Kind::Choice { items, combo: true, .. } if items == &["red", "green", "blue"])
        );
        // What the form expects, read from its scripts.
        let Kind::Text { rule, .. } = kinds[5] else {
            panic!("a text field");
        };
        assert_eq!(rule.problem("42"), None);
        assert_eq!(
            rule.problem("420").as_deref(),
            Some("Expects a number from 1 to 100")
        );
        assert_eq!(fields[0].label.as_deref(), Some("Your name"));
        // Measured from the top left: the text field is near the top.
        assert_eq!(fields[0].area, [20.0, 80.0, 220.0, 100.0]);
        assert!(fields[0].contains((100.0, 90.0)));
        assert!(fields.iter().all(Field::fillable));
    }

    #[test]
    fn values_are_set_and_saved() {
        let doc = open(pdf());
        let page = doc.page(0).unwrap();
        let ids: Vec<i32> = fields(&page).iter().map(|f| f.id).collect();
        let values = vec![
            (0, ids[0], Value::Text("Ada Lovelace".into())),
            (0, ids[1], Value::On(true)),
            (0, ids[3], Value::On(true)),
            (0, ids[4], Value::Chosen(vec![2])),
        ];
        // In a document: read back at once.
        set_all(&doc, &values);
        assert_eq!(
            value(&page, ids[0]),
            Some(Value::Text("Ada Lovelace".into()))
        );
        assert_eq!(value(&page, ids[1]), Some(Value::On(true)));
        // One radio button of the group chosen, the other not.
        assert_eq!(value(&page, ids[2]), Some(Value::On(false)));
        assert_eq!(value(&page, ids[3]), Some(Value::On(true)));
        assert_eq!(value(&page, ids[4]), Some(Value::Chosen(vec![2])));

        // Filled into the file: the same once it is opened again, and the
        // original bytes come first, unchanged.
        let original = pdf();
        let filled = fill(original.clone(), None, &values).unwrap();
        assert!(filled.starts_with(&original));
        let saved = open(filled);
        let page = saved.page(0).unwrap();
        let ids: Vec<i32> = fields(&page).iter().map(|f| f.id).collect();
        assert_eq!(
            value(&page, ids[0]),
            Some(Value::Text("Ada Lovelace".into()))
        );
        assert_eq!(value(&page, ids[1]), Some(Value::On(true)));
        assert_eq!(value(&page, ids[3]), Some(Value::On(true)));
        assert_eq!(value(&page, ids[4]), Some(Value::Chosen(vec![2])));
    }

    #[test]
    fn fields_of_encrypted_files_are_filled_and_stay_encrypted() {
        let dir = std::env::temp_dir().join(format!("makula-forms-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (plain, locked) = (dir.join("plain.pdf"), dir.join("locked.pdf"));
        std::fs::write(&plain, pdf()).unwrap();
        crate::save::save_as(
            &plain,
            None,
            &crate::save::Edits::default(),
            &locked,
            Some("secret"),
            crate::save::Signatures::Keep,
        )
        .unwrap();
        let bytes = std::fs::read(&locked).unwrap();
        let doc =
            poppler::Document::from_bytes(&glib::Bytes::from(&bytes[..]), Some("secret")).unwrap();
        let id = fields(&doc.page(0).unwrap())[0].id;
        let filled = fill(
            bytes,
            Some("secret"),
            &[(0, id, Value::Text("Grace".into()))],
        )
        .unwrap();
        // Without the password it does not open.
        assert!(poppler::Document::from_bytes(&glib::Bytes::from(&filled[..]), None).is_err());
        let doc = poppler::Document::from_bytes(&glib::Bytes::from_owned(filled), Some("secret"))
            .unwrap();
        assert_eq!(
            value(&doc.page(0).unwrap(), id),
            Some(Value::Text("Grace".into()))
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nothing_to_fill_keeps_the_bytes() {
        let bytes = pdf();
        assert_eq!(fill(bytes.clone(), None, &[]).unwrap(), bytes);
    }

    #[test]
    fn values_of_the_wrong_kind_are_refused() {
        let doc = open(pdf());
        let page = doc.page(0).unwrap();
        let ids: Vec<i32> = fields(&page).iter().map(|f| f.id).collect();
        assert!(!set(&page, ids[0], &Value::On(true)));
        assert!(!set(&page, 9999, &Value::Text("x".into())));
    }
}
