use crate::{
    app::{Bayonet, Launch},
    chrome, trace,
};
use adequate_booru_viewer::application_paths::{ApplicationPaths, Claim, PRODUCT};
use anyhow::Result;
use eternalist_apps::{Ingress, NativeApp, ProductIdentity, TraceGuard, WindowSpec, run_with};
use std::{path::PathBuf, time::Instant};

pub fn run(launch: Launch) -> Result<()> {
    let mut trace = None;
    let result = run_with(
        Ingress::Desktop,
        egui::Context::default(),
        |ctx, _ingress| {
            trace = Some(TraceGuard::arm()?);
            trace::startup("main.enter");
            chrome::install(ctx);
            let claim = match &launch {
                Launch::Sealed(_) => Claim::sparing(),
                Launch::Configured | Launch::Paused => Claim::adopting(),
            }?;
            for strand in &claim.strands {
                eprintln!("abv: {strand}");
            }
            Bayonet::open(ctx, claim, launch)
        },
    );
    if let Some(trace) = trace {
        trace.flush();
    }
    result
}

impl NativeApp for Bayonet {
    const PRODUCT: ProductIdentity = PRODUCT;
    const RELEASE: &'static str = env!("CARGO_PKG_VERSION");
    const WINDOW: WindowSpec = WindowSpec::new("adequate booru viewer", [1_440.0, 920.0]);
    const CRASH_REPORTS: bool = true;
    const SINGLE_INSTANCE: bool = true;

    fn instance_lock_path(paths: &ApplicationPaths) -> PathBuf {
        // Adoption may rename entire roots, including local data that contains state.
        // The live lock must stay outside every root that adoption can rename.
        let mut root = &paths.state;
        for candidate in [&paths.config, &paths.local_data, &paths.cache] {
            if root.starts_with(candidate) {
                root = candidate;
            }
        }
        root.with_file_name(format!("{}.instance.lock", PRODUCT.identifier()))
    }

    fn draw(&mut self, ui: &mut egui::Ui) {
        self.pulse(ui);
    }

    fn service_deadline(&self, now: Instant) -> Option<Instant> {
        Bayonet::service_deadline(self, now)
    }

    fn service_deadline_reached(&mut self, now: Instant) -> bool {
        Bayonet::service_deadline_reached(self, now)
    }

    fn water(
        &mut self,
        ctx: &egui::Context,
        pixels_per_point: f32,
        tooltip_rects: &[egui::Rect],
    ) -> brass_poolrooms::water::Frame {
        self.water_frame(ctx, pixels_per_point, tooltip_rects)
    }

    #[cfg(feature = "egui-test")]
    type Observation = crate::witness::State;

    #[cfg(feature = "egui-test")]
    fn observe(&self, text_edit_focused: bool) -> Self::Observation {
        self.witness_state(text_edit_focused)
    }
}
