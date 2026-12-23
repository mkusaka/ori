//! Notes attached to objects. Only the options are here until notes.c is ported.

use crate::hash::ObjectId;
use crate::string_list::StringList;

/// `struct display_notes_opt`
#[derive(Clone, Default)]
pub struct DisplayNotesOpt {
    /// `None` is -1.
    pub use_default_notes: Option<bool>,
    pub extra_notes_refs: StringList,
}

impl DisplayNotesOpt {
    pub fn new() -> DisplayNotesOpt {
        DisplayNotesOpt::default()
    }

    /// `enable_default_display_notes()`
    pub fn enable_default(&mut self, show_notes: &mut bool) {
        self.use_default_notes = Some(true);
        *show_notes = true;
    }

    /// `enable_ref_display_notes()`
    pub fn enable_ref(&mut self, _show_notes: &mut bool, _ref: &[u8]) {
        die!("not ported: notes references");
    }

    /// `disable_display_notes()`
    pub fn disable(&mut self, show_notes: &mut bool) {
        self.use_default_notes = None;
        self.extra_notes_refs.clear();
        *show_notes = false;
    }
}

pub fn load_display_notes(_opt: Option<&DisplayNotesOpt>) {}

pub fn format_display_notes(_oid: &ObjectId, _sb: &mut Vec<u8>, _output_encoding: &[u8], _raw: bool) {}
