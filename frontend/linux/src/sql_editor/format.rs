//! Snapshot and apply a bounded formatting request to its originating editor.
use super::*;
use sqarvo_sql_analysis::{MAX_BYTES, Profile, Refusal, format_range, try_job};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

type CurrentContext = Box<dyn Fn() -> Option<String>>;

#[derive(Default)]
pub(super) struct FormatState {
    pub(super) gate: Arc<tokio::sync::Mutex<()>>,
    job: RefCell<Option<Arc<AtomicBool>>>,
    driver: RefCell<Option<String>>,
    context: RefCell<Option<CurrentContext>>,
}

impl FormatState {
    pub fn set_context(&self, current: impl Fn() -> Option<String> + 'static) {
        self.invalidate();
        self.context.replace(Some(Box::new(current)));
    }

    fn identity(&self) -> Option<String> {
        self.context
            .borrow()
            .as_ref()
            .map_or_else(|| Some(String::new()), |current| current())
    }

    pub fn invalidate(&self) {
        if let Some(cancel) = self.job.borrow().as_ref() {
            cancel.store(true, Ordering::Release);
        }
    }
    pub fn dialect(&self, driver: Option<&str>) {
        self.invalidate();
        self.driver.replace(driver.map(str::to_owned));
    }

    pub fn install(
        self: &Rc<Self>,
        button: &gtk::Button,
        options: &gtk::MenuButton,
        view: &sourceview5::View,
        panel: &Rc<panel::Panel>,
    ) {
        let weak = Rc::downgrade(self);
        view.buffer().connect_changed(move |_| {
            if let Some(state) = weak.upgrade() {
                state.invalidate()
            }
        });
        let weak = Rc::downgrade(self);
        view.connect_unmap(move |_| {
            if let Some(state) = weak.upgrade() {
                state.invalidate()
            }
        });
        let weak = Rc::downgrade(self);
        let view = view.downgrade();
        let panel = Rc::downgrade(panel);
        let options = options.downgrade();
        button.connect_clicked(move |_| {
            let (Some(state), Some(view), Some(panel)) =
                (weak.upgrade(), view.upgrade(), panel.upgrade())
            else {
                return;
            };
            if let Some(options) = options.upgrade() {
                options.popdown();
            }
            view.grab_focus();
            if state.job.borrow().is_some() {
                panel.message(l10n::t("tabs.assist_busy"));
                return;
            }
            let Some(identity) = state.identity() else {
                panel.message(l10n::t("tabs.assist_busy"));
                return;
            };
            let Ok(permit) = state.gate.clone().try_lock_owned() else {
                panel.message(l10n::t("tabs.assist_busy"));
                return;
            };
            let buffer = view.buffer();
            if buffer.char_count() as usize > MAX_BYTES {
                panel.message(l10n::t("tabs.assist_limit"));
                return;
            }
            let selection = buffer
                .selection_bounds()
                .map(|(s, e)| (s.offset(), e.offset()));
            let (start, end) = buffer.bounds();
            let sql = buffer.text(&start, &end, true).to_string();
            if sql.len() > MAX_BYTES {
                panel.message(l10n::t("tabs.assist_limit"));
                return;
            }
            let (a, b) = selection.unwrap_or((0, buffer.char_count()));
            let (Some(start), Some(end)) = (
                sqarvo_sql_analysis::byte_at(&sql, a as usize),
                sqarvo_sql_analysis::byte_at(&sql, b as usize),
            ) else {
                return;
            };
            let range = start..end;
            let profile = Profile::from_driver(state.driver.borrow().as_deref());
            let cancel = Arc::new(AtomicBool::new(false));
            state.job.replace(Some(cancel.clone()));
            let deadline = Instant::now() + Duration::from_millis(250);
            let background = cancel.clone();
            let (sender, receiver) = async_channel::bounded(1);
            gio::spawn_blocking(move || {
                let _permit = permit;
                let result = try_job(|| format_range(&sql, range, profile, &background));
                let _ = sender.try_send(result);
            });
            let view = view.downgrade();
            let weak = Rc::downgrade(&state);
            let panel = Rc::downgrade(&panel);
            glib::spawn_future_local(async move {
                let result = receiver.recv().await;
                let (Some(state), Some(view), Some(panel)) =
                    (weak.upgrade(), view.upgrade(), panel.upgrade())
                else {
                    return;
                };
                state.job.take();
                let buffer = view.buffer();
                if cancel.load(Ordering::Acquire)
                    || state.identity().as_ref() != Some(&identity)
                    || !view.is_mapped()
                    || selection
                        != buffer
                            .selection_bounds()
                            .map(|(s, e)| (s.offset(), e.offset()))
                {
                    return;
                }
                if Instant::now() > deadline {
                    panel.message(l10n::t("tabs.assist_timeout"));
                    return;
                }
                match result {
                    Ok(Some(Ok(output))) => {
                        let mut start = buffer.iter_at_offset(a);
                        let mut end = buffer.iter_at_offset(b);
                        if buffer.text(&start, &end, true).as_str() != output {
                            buffer.begin_user_action();
                            buffer.delete(&mut start, &mut end);
                            buffer.insert(&mut start, &output);
                            buffer.end_user_action();
                        }
                    }
                    Ok(Some(Err(error))) => panel.message(&l10n::tf(
                        "tabs.assist_refused",
                        &[(
                            "reason",
                            l10n::t(match error {
                                Refusal::Size => "tabs.assist_limit",
                                Refusal::Cancelled => "tabs.assist_cancelled",
                                Refusal::Compound => "tabs.assist_compound",
                                Refusal::NoStatement => "tabs.assist_empty",
                                Refusal::Syntax => "tabs.assist_syntax",
                                Refusal::Dialect => "tabs.assist_dialect",
                                Refusal::Span => "tabs.assist_span",
                                Refusal::Drift => "tabs.assist_drift",
                            })
                            .to_string(),
                        )],
                    )),
                    _ => panel.message(l10n::t("tabs.assist_busy")),
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pump_until(ready: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        let context = glib::MainContext::default();
        while !ready() {
            assert!(Instant::now() < deadline, "GTK callback did not settle");
            context.iteration(false);
        }
    }

    #[test]
    #[ignore = "requires the isolated GTK display"]
    fn sql_format_pending_snapshot_and_shared_analysis_permit() {
        adw::init().expect("isolated GTK display");
        let editor = SqlEditor::new(EditorMode::Query);
        editor.set_dialect(Some("sqlite"));
        let identity = Rc::new(Cell::new(1u64));
        let gate = editor.bind_analysis_context({
            let identity = identity.clone();
            move || Some(identity.get().to_string())
        });
        let window = gtk::Window::builder().child(editor.widget()).build();
        window.present();
        pump_until(|| editor.view().is_mapped());
        let format = editor
            .options
            .popover()
            .unwrap()
            .child()
            .unwrap()
            .last_child()
            .unwrap()
            .downcast::<gtk::Button>()
            .unwrap();
        assert_eq!(
            format.label().as_deref(),
            Some(l10n::t("tabs.assist_format"))
        );
        let buffer = editor.buffer();
        let text = || buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
        let sql = "SELECT '汉' FROM widgets WHERE id=1;";
        editor.set_sql(sql);
        let completion_permit = gate.clone().try_lock_owned().unwrap();
        format.emit_clicked();
        assert!(editor.formatter.job.borrow().is_none());
        assert!(editor.panel.container.is_visible());
        assert_eq!(text().as_str(), sql);
        drop(completion_permit);
        editor.panel.close();

        // The worker releases this same gate after enqueueing its formatting result.
        // Keep the GLib loop stopped until the snapshot has been deliberately changed.
        let start_and_wait_for_worker = || {
            format.emit_clicked();
            assert!(editor.formatter.job.borrow().is_some());
            let deadline = Instant::now() + Duration::from_secs(3);
            while gate.try_lock().is_err() {
                assert!(
                    Instant::now() < deadline,
                    "background formatting did not finish"
                );
                std::thread::yield_now();
            }
        };
        let drain = || pump_until(|| editor.formatter.job.borrow().is_none());
        start_and_wait_for_worker();
        editor.set_sql("SELECT '新修订';");
        drain();
        assert_eq!(text().as_str(), "SELECT '新修订';");

        editor.set_sql(sql);
        start_and_wait_for_worker();
        buffer.select_range(&buffer.start_iter(), &buffer.iter_at_offset(6));
        drain();
        assert_eq!(text().as_str(), sql);
        assert_eq!(buffer.selection_bounds().unwrap().1.offset(), 6);

        buffer.place_cursor(&buffer.end_iter());
        start_and_wait_for_worker();
        identity.set(2);
        drain();
        assert_eq!(text().as_str(), sql);
        assert!(!editor.panel.container.is_visible());

        start_and_wait_for_worker();
        drain();
        assert_eq!(text().as_str(), "SELECT '汉'\nFROM widgets\nWHERE id=1;");
        buffer.undo();
        assert_eq!(text().as_str(), sql);
        window.close();
    }
}
