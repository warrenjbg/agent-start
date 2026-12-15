//! Keeping Hermes' default model in step with the served model (item 10; Strata Control 0.1.80 refuses requests
//! for a model that is not loaded). When: core::alias_controller's rules (while a loaded model serves, one attempt
//! per (model, address) per app run, one hermes run at a time). How: core::hermes_alias::sync_default through the
//! `Pc` seam (a recorder in the tests). The model id is the one the running engine reports (the name it answers
//! to), the address this app's configured port on 127.0.0.1.

use std::sync::Arc;

use agent_start_core::alias_controller::{AliasController, AliasView};
use agent_start_core::toasts::ToastAction;
use agent_start_system::toasts::OnAction;

use super::{EngineCtl, Ev};

impl EngineCtl {
    /// Every status poll while serving (with the alias check): start the one update due, or say once per app run
    /// that Hermes is not there.
    pub(super) fn default_check(&mut self) {
        let model = self.model.clone();
        let view = AliasView {
            active: self.ui == super::Ui::Serving,
            loaded: self.loaded,
            model_id: model.as_deref(),
            port: self.cfg.get("port").and_then(serde_json::Value::as_i64),
            supported: true, // Strata and llama.cpp alike
            destroyed: false,
        };
        // one hermes writer at a time: not while the alias update runs (each re-checks when its result arrives)
        if !self.hermes_default.pref || self.alias.busy || AliasController::target(&view).is_none() {
            return;
        }
        let pc = self.pc.clone();
        let find = move || pc.find_hermes();
        if self.hermes_default.hermes_path(&find).is_none() {
            if !self.hermes_missing_told {
                self.hermes_missing_told = true;
                let tx = self.toast_tx.clone();
                let on_action: OnAction = Arc::new(move |a: ToastAction| {
                    let _ = tx.send(a);
                });
                self.pc.toast("Hermes not found", "Its default model was not changed (Settings can turn this off)", &[],
                              on_action);
            }
            return;
        }
        let Some(job) = self.hermes_default.check(&view, &find) else { return };
        let (tx, pc) = (self.tx.clone(), self.pc.clone());
        let spawned = std::thread::Builder::new().name("hermes-default".into()).spawn(move || {
            let res = pc.hermes_default(&job.exe, &job.model, &job.url);
            let _ = tx.send(Ev::HermesDefault(job.model, res));
        });
        if spawned.is_err() {
            self.hermes_default.busy = false;
        }
    }
}
