//! Page contract for the shared design-tab session and submission lifecycle.

use super::*;
use crate::layout::{Metrics, Tier};
use crate::proto::services::v1::{ReadSnapshotResponse, SchemaFieldCapabilities};

pub(in crate::tabs) trait DesignPage {
    fn widget(&self) -> &gtk::Box;
    fn name(&self) -> String;
    fn dirty(&self) -> bool;
    fn draft_revision(&self) -> u64;
    fn loading(&self);
    fn failed(&self, reason: &str);
    fn disconnected(&self, reason: &str);
    fn set_retry(&self, action: Box<dyn Fn()>);
    fn set_plan_action(&self, action: Box<dyn Fn()>);
    fn ready_draft(&self, capabilities: SchemaFieldCapabilities);
    fn ready_snapshot(&self, snapshot: ReadSnapshotResponse, driver: Option<&str>);
    fn install_readback(&self, snapshot: ReadSnapshotResponse, driver: Option<&str>);
    fn prepare_submission(self: Rc<Self>) -> Result<(u64, Submission), &'static str>;
    fn revision_is(&self, revision: u64) -> bool;
    fn take_plan_parent(&self) -> gtk::Widget;
    fn set_plan_feedback(&self, message: Option<String>, pending: bool, blocked: bool, retry: bool);
    fn acknowledge_saved_structure(&self);
    fn apply_metrics(&self, tier: Tier, metrics: &Metrics);
}

impl DesignPage for TableDesignPage {
    fn widget(&self) -> &gtk::Box {
        self.widget()
    }

    fn name(&self) -> String {
        self.name()
    }

    fn dirty(&self) -> bool {
        self.dirty()
    }

    fn draft_revision(&self) -> u64 {
        self.draft_revision()
    }

    fn loading(&self) {
        self.loading();
    }

    fn failed(&self, reason: &str) {
        self.failed(reason);
    }

    fn disconnected(&self, reason: &str) {
        self.disconnected(reason);
    }

    fn set_retry(&self, action: Box<dyn Fn()>) {
        self.set_retry(action);
    }

    fn set_plan_action(&self, action: Box<dyn Fn()>) {
        self.set_plan_action(action);
    }

    fn ready_draft(&self, capabilities: SchemaFieldCapabilities) {
        self.ready(Draft::new(String::new(), Some(capabilities)));
    }

    fn ready_snapshot(&self, snapshot: ReadSnapshotResponse, driver: Option<&str>) {
        self.ready(Draft::from_snapshot(snapshot, driver));
    }

    fn install_readback(&self, snapshot: ReadSnapshotResponse, driver: Option<&str>) {
        self.install_readback(Draft::from_snapshot(snapshot, driver));
    }

    fn prepare_submission(self: Rc<Self>) -> Result<(u64, Submission), &'static str> {
        TableDesignPage::prepare_submission(&self)
    }

    fn revision_is(&self, revision: u64) -> bool {
        self.revision_is(revision)
    }

    fn take_plan_parent(&self) -> gtk::Widget {
        self.take_plan_parent()
    }

    fn set_plan_feedback(
        &self,
        message: Option<String>,
        pending: bool,
        blocked: bool,
        retry: bool,
    ) {
        self.set_plan_feedback(message, pending, blocked, retry);
    }

    fn acknowledge_saved_structure(&self) {
        self.acknowledge_saved_structure();
    }

    fn apply_metrics(&self, tier: Tier, metrics: &Metrics) {
        self.apply_metrics(tier, metrics);
    }
}
