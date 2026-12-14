//! GtkSourceView owns the popup, its focus and the proposal list. Each result
//! is stamped for the exact caret, buffer revision and external session context.
use std::{
    cell::{Cell, OnceCell, RefCell},
    future::Future,
    ops::Range,
    pin::Pin,
    rc::Rc,
};

use glib::subclass::prelude::*;
use gtk::{gdk, gio, glib};
use sourceview5::{prelude::*, subclass::prelude::*};

pub(crate) struct Request {
    pub sql: String,
    pub cursor: i32,
    pub explicit: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CandidateKind {
    Keyword,
    Function,
    Database,
    Schema,
    Table,
    View,
    Field,
    Alias,
    Operator,
}

impl CandidateKind {
    fn icon(self) -> &'static str {
        use crate::{backend::metadata::kind_icon, proto::services::v1::ObjectKind};

        match self {
            Self::Keyword => "format-text-bold-symbolic",
            Self::Function => kind_icon(ObjectKind::Function),
            Self::Database => kind_icon(ObjectKind::Catalog),
            Self::Schema => kind_icon(ObjectKind::Schema),
            Self::Table => kind_icon(ObjectKind::Table),
            Self::View => kind_icon(ObjectKind::View),
            Self::Field => kind_icon(ObjectKind::Column),
            Self::Alias => "insert-link-symbolic",
            Self::Operator => "list-add-symbolic",
        }
    }
}

pub(crate) struct Candidate {
    pub kind: CandidateKind,
    pub text: String,
    pub name: String,
    pub detail: String,
}

pub(crate) struct Batch {
    pub identity: u64,
    pub range: Range<i32>,
    pub candidates: Vec<Candidate>,
}

type Load = dyn Fn(Request) -> Pin<Box<dyn Future<Output = Option<Batch>>>>;
type Valid = dyn Fn(u64) -> bool;

struct Source {
    load: Box<Load>,
    valid: Box<Valid>,
    revision: Rc<Cell<u64>>,
    serial: Cell<u64>,
    dismissal: Rc<Cell<u64>>,
    composing: Rc<Cell<bool>>,
    accepting: Cell<bool>,
    auto_revision: Cell<Option<u64>>,
    pending: Cell<Option<glib::SourceId>>,
}

struct Item {
    candidate: Candidate,
    identity: u64,
    range: Range<i32>,
    revision: u64,
    caret: i32,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Proposal {
        pub(super) item: OnceCell<Item>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Proposal {
        const NAME: &'static str = "SqarvoSqlCompletionProposal";
        type Type = super::Proposal;
        type Interfaces = (sourceview5::CompletionProposal,);
    }
    impl ObjectImpl for Proposal {}
    impl CompletionProposalImpl for Proposal {}

    // GTK recycles the native rows. Hold only weak presentation targets so an
    // unmapped popup cannot keep an obsolete completion context or buffer alive.
    struct RowTarget {
        row: glib::WeakRef<gtk::Widget>,
        context: glib::WeakRef<sourceview5::CompletionContext>,
        proposal: glib::WeakRef<sourceview5::CompletionProposal>,
    }

    #[derive(Default)]
    pub struct Provider {
        rows: RefCell<Vec<Rc<RowTarget>>>,
        pub(super) source: OnceCell<Rc<Source>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Provider {
        const NAME: &'static str = "SqarvoSqlCompletionProvider";
        type Type = super::Provider;
        type Interfaces = (sourceview5::CompletionProvider,);
    }
    impl ObjectImpl for Provider {}

    impl CompletionProviderImpl for Provider {
        fn populate_future(
            &self,
            context: &sourceview5::CompletionContext,
        ) -> Pin<Box<dyn Future<Output = Result<gio::ListModel, glib::Error>>>> {
            let model = gio::ListStore::new::<super::Proposal>();
            if context.activation() != sourceview5::CompletionActivation::UserRequested {
                return Box::pin(std::future::ready(Ok(model.upcast())));
            }
            let pending = self.fill(context, &model);
            Box::pin(async move {
                pending.await;
                Ok(model.upcast())
            })
        }

        fn refilter(&self, _: &sourceview5::CompletionContext, model: &gio::ListModel) {
            if let (Some(source), Some(store)) =
                (self.source.get(), model.downcast_ref::<gio::ListStore>())
                && let Some(proposal) = store.item(0).and_downcast::<super::Proposal>()
                && proposal
                    .imp()
                    .item
                    .get()
                    .is_some_and(|i| i.revision != source.revision.get())
            {
                store.remove_all();
            }
        }

        fn key_activates(
            &self,
            _: &sourceview5::CompletionContext,
            _: &sourceview5::CompletionProposal,
            key: gdk::Key,
            mask: gdk::ModifierType,
        ) -> bool {
            mask.is_empty() && matches!(key, gdk::Key::Tab | gdk::Key::Return | gdk::Key::KP_Enter)
        }

        fn display(
            &self,
            context: &sourceview5::CompletionContext,
            proposal: &sourceview5::CompletionProposal,
            cell: &sourceview5::CompletionCell,
        ) {
            let Some(item) = proposal
                .downcast_ref::<super::Proposal>()
                .and_then(|p| p.imp().item.get())
            else {
                return;
            };
            use sourceview5::CompletionColumn;
            let candidate = &item.candidate;
            let metrics = crate::layout::Metrics::for_tier(crate::layout::current_tier());
            let (text, max_chars) = match cell.column() {
                CompletionColumn::Icon => {
                    cell.set_icon_name(candidate.kind.icon());
                    return;
                }
                CompletionColumn::TypedText => {
                    self.bind_row_click(context, proposal, cell);
                    (&candidate.name, metrics.query_completion_name_chars)
                }
                CompletionColumn::After => {
                    (&candidate.detail, metrics.query_completion_detail_chars)
                }
                _ => {
                    cell.set_text(None);
                    return;
                }
            };
            // Keep the accessible contents intact when GTK ellipsizes the visible label.
            cell.set_text(Some(text));
            if let Some(label) = cell.widget().and_downcast::<gtk::Label>() {
                label.set_xalign(0.);
                label.set_single_line_mode(true);
                label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                label.set_max_width_chars(max_chars);
            }
        }

        fn activate(
            &self,
            context: &sourceview5::CompletionContext,
            proposal: &sourceview5::CompletionProposal,
        ) {
            let Some(item) = proposal
                .downcast_ref::<super::Proposal>()
                .and_then(|p| p.imp().item.get())
            else {
                return;
            };
            let Some(source) = self.source.get() else {
                return;
            };
            let Some(view) = context.view() else { return };
            let buffer = view.buffer();
            if !view.is_editable()
                || buffer.has_selection()
                || source.revision.get() != item.revision
                || buffer.cursor_position() != item.caret
                || !(source.valid)(item.identity)
            {
                return;
            }
            let mut start = buffer.iter_at_offset(item.range.start);
            let mut end = buffer.iter_at_offset(item.range.end);
            source.accepting.set(true);
            buffer.begin_user_action();
            buffer.delete(&mut start, &mut end);
            buffer.insert(&mut start, &item.candidate.text);
            buffer.end_user_action();
            source.accepting.set(false);
        }
    }

    impl Provider {
        /// GtkSourceView 5.18 divides the list allocation equally by its proposal
        /// count. With a short list the scroller can allocate unused space below
        /// the last row. Let GTK pick the native row and use its bound proposal.
        fn bind_row_click(
            &self,
            context: &sourceview5::CompletionContext,
            proposal: &sourceview5::CompletionProposal,
            cell: &sourceview5::CompletionCell,
        ) {
            let Some(row) = cell.ancestor(gtk::ListBoxRow::static_type()) else {
                return;
            };
            let mut rows = self.rows.borrow_mut();
            rows.retain(|target| target.row.upgrade().is_some());
            if let Some(target) = rows
                .iter()
                .find(|target| target.row.upgrade().as_ref() == Some(&row))
            {
                target.context.set(Some(context));
                target.proposal.set(Some(proposal));
                return;
            }
            let target = Rc::new(RowTarget {
                row: row.downgrade(),
                context: context.downgrade(),
                proposal: proposal.downgrade(),
            });
            rows.push(target.clone());
            let provider = self.obj().downgrade();
            let click = gtk::GestureClick::new();
            click.set_button(gdk::BUTTON_PRIMARY);
            click.set_propagation_phase(gtk::PropagationPhase::Capture);
            click.connect_pressed(move |gesture, _, _, _| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                let (Some(provider), Some(context), Some(proposal)) = (
                    provider.upgrade(),
                    target.context.upgrade(),
                    target.proposal.upgrade(),
                ) else {
                    return;
                };
                let Some(completion) = context.completion() else {
                    return;
                };
                completion.block_interactive();
                provider.activate(&context, &proposal);
                completion.hide();
                completion.unblock_interactive();
            });
            row.add_controller(click);
        }

        fn fill(
            &self,
            context: &sourceview5::CompletionContext,
            store: &gio::ListStore,
        ) -> Pin<Box<dyn Future<Output = ()>>> {
            let Some(source) = self.source.get().cloned() else {
                store.remove_all();
                return Box::pin(async {});
            };
            let serial = source.serial.get().wrapping_add(1);
            source.serial.set(serial);
            let Some(view) = context.view() else {
                store.remove_all();
                return Box::pin(async {});
            };
            let buffer = view.buffer();
            let cursor = buffer.cursor_position();
            let explicit = source.auto_revision.take() != Some(source.revision.get());
            if !view.has_focus()
                || !view.is_editable()
                || buffer.has_selection()
                || source.composing.get()
                || buffer.char_count() as usize > sqarvo_sql_analysis::MAX_BYTES
            {
                store.remove_all();
                return Box::pin(async {});
            }
            let sql = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
            if sql.len() > sqarvo_sql_analysis::MAX_BYTES {
                store.remove_all();
                return Box::pin(async {});
            }
            if !explicit && context.word().chars().count() < 2 {
                let mut prev = buffer.iter_at_offset(cursor);
                if !prev.backward_char() || !matches!(prev.char(), '.' | ' ' | '*') {
                    store.remove_all();
                    return Box::pin(async {});
                }
            }
            let revision = source.revision.get();
            let dismissal = source.dismissal.get();
            let view = view.downgrade();
            let context = context.downgrade();
            let store = store.clone();
            let load = (source.load)(Request {
                sql: sql.into(),
                cursor,
                explicit,
            });
            Box::pin(async move {
                let Some(batch) = load.await else {
                    if source.serial.get() == serial {
                        store.remove_all();
                        if crate::qa::sql_editor_probe() && source.revision.get() == revision {
                            eprintln!("[qa.sql-completion] no-batch");
                        }
                    }
                    return;
                };
                let Some(view) = view.upgrade() else { return };
                if !view.has_focus()
                    || !view.is_editable()
                    || source.serial.get() != serial
                    || source.dismissal.get() != dismissal
                    || source.revision.get() != revision
                    || buffer.has_selection()
                    || buffer.cursor_position() != cursor
                    || !(source.valid)(batch.identity)
                    || batch.range.start < 0
                    || batch.range.start > cursor
                    || batch.range.end < cursor
                    || batch.range.end > buffer.char_count()
                {
                    return;
                }
                let proposals: Vec<super::Proposal> = batch
                    .candidates
                    .into_iter()
                    .take(256)
                    .map(|candidate| {
                        let p: super::Proposal = glib::Object::new();
                        let _ = p.imp().item.set(Item {
                            candidate,
                            identity: batch.identity,
                            range: batch.range.clone(),
                            revision,
                            caret: cursor,
                        });
                        p
                    })
                    .collect();
                // GtkSourceView hides rows when clearing the previous context and
                // populates them on the next frame. GTK needs a nonempty initial
                // requisition so its native popup can map and receive that frame.
                let mut child = view.first_child();
                while let Some(widget) = child {
                    if widget.is::<gtk::Popover>() && widget.has_css_class("completion") {
                        let minimum = crate::layout::gap(crate::layout::Gap::Sm);
                        widget.set_size_request(minimum, minimum);
                    }
                    child = widget.next_sibling();
                }
                store.splice(0, store.n_items(), &proposals);
                if crate::qa::sql_editor_probe() {
                    eprintln!("[qa.sql-completion] proposals={}", proposals.len());
                }
                if !proposals.is_empty() {
                    // In GtkSourceView 5.18 an empty interactive context can
                    // leave a deferred hide on the frame clock even after the
                    // new context has rows. Present that same native popup once
                    // its model is attached, without another provider request.
                    let weak = view.downgrade();
                    glib::timeout_add_local_once(std::time::Duration::from_millis(45), move || {
                        let (Some(view), Some(context)) = (weak.upgrade(), context.upgrade())
                        else {
                            return;
                        };
                        if context.n_items() == 0
                            || !view.has_focus()
                            || !view.is_mapped()
                            || source.serial.get() != serial
                            || source.dismissal.get() != dismissal
                            || source.revision.get() != revision
                            || buffer.cursor_position() != cursor
                            || buffer.has_selection()
                            || !(source.valid)(batch.identity)
                        {
                            return;
                        }
                        let mut child = view.first_child();
                        while let Some(widget) = child {
                            if widget.has_css_class("completion")
                                && let Some(popup) = widget.downcast_ref::<gtk::Popover>()
                            {
                                // The native completion list exposes its attached
                                // model as a GObject property. If that model was
                                // replaced, only its owning request may present it.
                                if !popup.is_mapped()
                                    && popup.find_property("context").is_some_and(|p| {
                                        p.value_type()
                                            == sourceview5::CompletionContext::static_type()
                                    })
                                    && popup
                                        .property::<Option<sourceview5::CompletionContext>>(
                                            "context",
                                        )
                                        .as_ref()
                                        == Some(&context)
                                {
                                    popup.popup();
                                }
                                break;
                            }
                            child = widget.next_sibling();
                        }
                    });
                }
            })
        }
    }
}

glib::wrapper! { pub struct Proposal(ObjectSubclass<imp::Proposal>) @implements sourceview5::CompletionProposal; }
glib::wrapper! { pub struct Provider(ObjectSubclass<imp::Provider>) @implements sourceview5::CompletionProvider; }

fn schedule_typing(view: &sourceview5::View, source: &Rc<Source>) {
    let weak_view = view.downgrade();
    let weak_source = Rc::downgrade(source);
    let changes =
        gtk::TextBufferNotifyFlags::AFTER_INSERT | gtk::TextBufferNotifyFlags::AFTER_DELETE;
    view.buffer()
        .add_commit_notify(changes, move |buffer, change, start, count| {
            let Some(source) = weak_source.upgrade() else {
                return;
            };
            if let Some(pending) = source.pending.take() {
                pending.remove();
            }
            let revision = source.revision.get().wrapping_add(1);
            source.revision.set(revision);
            source.auto_revision.set(None);
            if change != gtk::TextBufferNotifyFlags::AFTER_INSERT
                || count != 1
                || source.accepting.get()
                || source.composing.get()
            {
                return;
            }
            let pos = start as i32;
            let mut previous = buffer.iter_at_offset(pos);
            let ch = previous.char();
            let word = |c: char| c == '_' || c.is_alphanumeric();
            if !matches!(ch, '.' | ' ' | '*')
                && !(word(ch) && previous.backward_char() && word(previous.char()))
            {
                return;
            }
            let weak_view = weak_view.clone();
            let weak_source = weak_source.clone();
            let dismissal = source.dismissal.get();
            let timer =
                glib::timeout_add_local_once(std::time::Duration::from_millis(65), move || {
                    let (Some(view), Some(source)) = (weak_view.upgrade(), weak_source.upgrade())
                    else {
                        return;
                    };
                    source.pending.take();
                    let buffer = view.buffer();
                    if source.revision.get() == revision
                        && source.dismissal.get() == dismissal
                        && !source.composing.get()
                        && view.has_focus()
                        && view.is_mapped()
                        && view.is_editable()
                        && !buffer.has_selection()
                        && buffer.cursor_position() == pos + 1
                    {
                        source.auto_revision.set(Some(revision));
                        view.completion().show();
                    }
                });
            source.pending.set(Some(timer));
        });
}

pub(crate) fn install(
    view: &sourceview5::View,
    load: impl Fn(Request) -> Pin<Box<dyn Future<Output = Option<Batch>>>> + 'static,
    valid: impl Fn(u64) -> bool + 'static,
) {
    let revision = Rc::new(Cell::new(0u64));
    let dismissal = Rc::new(Cell::new(0u64));
    let composing = Rc::new(Cell::new(false));
    view.connect_preedit_changed({
        let composing = composing.clone();
        let dismissal = dismissal.clone();
        move |view, text| {
            composing.set(!text.is_empty());
            if composing.get() {
                dismissal.set(dismissal.get().wrapping_add(1));
                view.completion().hide();
            }
        }
    });
    view.connect_has_focus_notify({
        let dismissal = dismissal.clone();
        move |view| {
            if !view.has_focus() {
                dismissal.set(dismissal.get().wrapping_add(1));
            }
        }
    });
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed({
        let dismissal = dismissal.clone();
        move |_, key, _, modifiers| {
            if key == gdk::Key::Escape
                || (key == gdk::Key::space && modifiers.contains(gdk::ModifierType::CONTROL_MASK))
            {
                dismissal.set(dismissal.get().wrapping_add(1));
            }
            glib::Propagation::Proceed
        }
    });
    view.add_controller(keys);
    let provider: Provider = glib::Object::new();
    let source = Rc::new(Source {
        load: Box::new(load),
        valid: Box::new(valid),
        revision,
        serial: Cell::new(0),
        dismissal,
        composing,
        accepting: Cell::new(false),
        auto_revision: Cell::new(None),
        pending: Cell::new(None),
    });
    schedule_typing(view, &source);
    let _ = provider.imp().source.set(source);
    let completion = view.completion();
    completion.set_show_icons(true);
    completion.set_select_on_show(true);
    completion.add_provider(&provider);
}
