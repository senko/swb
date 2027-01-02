//! Which changes of the DOM concern the states of the form controls
//! ([`Forms`] and their element states). The drain of the journal asks
//! ([`FormsChanges`]), and keeps the states without a rebuild when no change
//! of its batch does (ADR 0028 section 3).
//!
//! What the states come from, and so what concerns them:
//!
//! - the elements that [`is_read`] names: the controls with their options,
//!   and the containers that give a control its form owner (`form`), disable
//!   it (`fieldset`, `legend`, `optgroup`) or bar it from validation
//!   (`datalist`). A subtree with one of them that is added or removed
//!   concerns the states, and so does a change of an attribute of one of
//!   them, except the attributes that [`is_never_read`] names;
//! - the elements with an `id`, while a control names its form by the
//!   attribute `form`;
//! - the text of a `textarea`, which is its default value, and the text of an
//!   option of a `required` select: an empty value is missing.
//!
//! All other elements, attributes and texts concern nothing. The elements
//! count in every tree of the arena, also in detached ones: a node can have
//! left the document after the change that moved it.

use swb_dom::{Document, ElementData, NodeId, QualName, local_name};

use super::{ControlType, Forms};

/// What the states of a document read besides the elements of [`is_read`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Reads {
    /// The elements with an `id`: a control has a `form` attribute.
    ids: bool,
    /// The text of any node: a `textarea` has element children, whose text
    /// counts for its value, or a select is `required`.
    texts: bool,
}

impl Reads {
    /// Adds what the state of the control `node` reads.
    pub(super) fn add_control(&mut self, doc: &Document, node: NodeId, ty: ControlType) {
        self.add_element(doc, node);
        self.texts |= match ty {
            ControlType::TextArea => doc.element_children(node).next().is_some(),
            ControlType::Select => doc.element(node).is_some_and(|e| e.has_attr("required")),
            _ => false,
        };
    }

    /// Adds what the form owner of the listed element `node` reads.
    pub(super) fn add_element(&mut self, doc: &Document, node: NodeId) {
        self.ids |= doc.element(node).is_some_and(|e| e.has_attr("form"));
    }
}

/// True for the elements that the states read.
fn is_read(e: &ElementData) -> bool {
    e.is_html()
        && matches!(
            *e.local_name(),
            local_name!("input")
                | local_name!("textarea")
                | local_name!("select")
                | local_name!("button")
                | local_name!("option")
                | local_name!("optgroup")
                | local_name!("form")
                | local_name!("fieldset")
                | local_name!("legend")
                | local_name!("datalist")
        )
        || e.is_form_associated()
}

/// True for the attributes that no state reads on any element: those that
/// scripts often change for styles and accessibility.
fn is_never_read(name: &str) -> bool {
    matches!(
        name,
        "class" | "style" | "title" | "role" | "tabindex" | "hidden"
    ) || name.starts_with("aria-")
        || name.starts_with("data-")
}

/// Whether the changes of one batch concern the states.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FormsChanges {
    reads: Reads,
    concerned: bool,
}

impl FormsChanges {
    /// For a batch of changes since `forms` were built.
    pub(crate) fn new(forms: &Forms) -> Self {
        FormsChanges {
            reads: forms.reads,
            concerned: false,
        }
    }

    /// True if a change so far concerns the states.
    pub(crate) fn concerned(self) -> bool {
        self.concerned
    }

    /// Notes the element `e` of a subtree that was added or removed.
    #[inline]
    pub(crate) fn note_moved(&mut self, e: &ElementData) {
        self.concerned = self.concerned || is_read(e) || (self.reads.ids && e.id().is_some());
    }

    /// Notes a change of the children of `parent`, or of the text of a child.
    pub(crate) fn note_content(&mut self, doc: &Document, parent: NodeId) {
        self.concerned = self.concerned
            || self.reads.texts
            || doc.is_html_element(parent, &local_name!("textarea"));
    }

    /// Notes a change of the attribute `name` of `element`.
    pub(crate) fn note_attribute(&mut self, doc: &Document, element: NodeId, name: &QualName) {
        if self.concerned {
            return;
        }
        self.concerned = if &*name.local == "id" {
            self.reads.ids
        } else {
            !is_never_read(&name.local) && doc.element(element).is_none_or(is_read)
        };
    }
}
