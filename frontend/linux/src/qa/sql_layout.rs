//! Hosts a real workspace at the size of the compact acceptance viewport.

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

use crate::layout::{Metrics, Tier};

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct WorkspaceLayoutContainer;

    #[glib::object_subclass]
    impl ObjectSubclass for WorkspaceLayoutContainer {
        const NAME: &'static str = "SqarvoQaWorkspaceLayoutContainer";
        type Type = super::WorkspaceLayoutContainer;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for WorkspaceLayoutContainer {
        fn dispose(&self) {
            if let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for WorkspaceLayoutContainer {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let (width, height) = dimensions();
            let size = if orientation == gtk::Orientation::Horizontal {
                width
            } else {
                height
            };
            (size, size, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            if let Some(child) = self.obj().first_child() {
                let (target_width, target_height) = dimensions();
                let x = (width - target_width) / 2;
                let y = (height - target_height) / 2;
                child.size_allocate(&gtk::Allocation::new(x, y, target_width, target_height), -1);
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            if let Some(child) = self.obj().first_child() {
                self.obj().snapshot_child(&child, snapshot);
            }
        }
    }
}

glib::wrapper! {
    pub struct WorkspaceLayoutContainer(ObjectSubclass<imp::WorkspaceLayoutContainer>)
        @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl WorkspaceLayoutContainer {
    pub(crate) fn new(child: &impl IsA<gtk::Widget>) -> Self {
        let container: Self = glib::Object::new();
        child.set_parent(&container);
        container
    }
}

fn dimensions() -> (i32, i32) {
    let compact = Metrics::for_tier(Tier::Compact);
    (compact.min_window_width, compact.min_window_height)
}
