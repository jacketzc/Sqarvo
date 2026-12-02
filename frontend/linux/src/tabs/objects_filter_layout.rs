//! Width negotiation for the native Objects search entry.
//!
//! A horizontal box can allocate between the slot's minimum and preferred
//! widths. A flexible spacer expands, so the search stays alongside column controls.

use gtk::{glib, prelude::*, subclass::prelude::*};

use crate::layout::Metrics;

mod imp {
    use super::*;
    use std::cell::Cell;

    #[derive(Default)]
    pub struct ObjectsFilterLayout {
        pub widths: Cell<(i32, i32)>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ObjectsFilterLayout {
        const NAME: &'static str = "SqarvoObjectsFilterLayout";
        type Type = super::ObjectsFilterLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for ObjectsFilterLayout {}

    impl LayoutManagerImpl for ObjectsFilterLayout {
        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            if orientation == gtk::Orientation::Horizontal {
                let (minimum, preferred) = self.widths.get();
                return (minimum, preferred, -1, -1);
            }
            widget
                .first_child()
                .map_or((0, 0, -1, -1), |entry| entry.measure(orientation, for_size))
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, baseline: i32) {
            if let Some(entry) = widget.first_child() {
                entry.allocate(width, height, baseline, None);
            }
        }
    }
}

glib::wrapper! {
    pub struct ObjectsFilterLayout(ObjectSubclass<imp::ObjectsFilterLayout>)
        @extends gtk::LayoutManager;
}

impl ObjectsFilterLayout {
    pub(super) fn new(metrics: &Metrics) -> Self {
        let layout: Self = glib::Object::new();
        layout.apply_metrics(metrics);
        layout
    }

    pub(super) fn apply_metrics(&self, metrics: &Metrics) {
        let widths = (
            metrics.objects_filter_min_width,
            metrics.objects_filter_width,
        );
        if self.imp().widths.replace(widths) != widths {
            self.layout_changed();
        }
    }
}
