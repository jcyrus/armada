use std::collections::HashMap;

use armada_core::{ExitReason, VesselId};

use crate::error::Result;
use crate::shared::SharedGrid;
use crate::sink::OutputSink;
use crate::vessel::{Vessel, VesselSpec};

/// The set of vessels this process is supervising.
///
/// Deliberately plain. Its job at M0 is to exist, so that M1 wraps a daemon
/// around it rather than restructuring the API: vessels are already addressed
/// by [`VesselId`] rather than held as bare values, which is the shape the
/// daemon and, later, the out-of-process `armada-shim` both need.
#[derive(Default)]
pub struct VesselRegistry {
    vessels: HashMap<VesselId, Vessel>,
}

impl VesselRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Spawn a vessel and take ownership of it.
    pub fn spawn(&mut self, spec: VesselSpec, sink: impl OutputSink) -> Result<VesselId> {
        let vessel = Vessel::spawn(spec, sink)?;
        let id = vessel.id().clone();
        self.vessels.insert(id.clone(), vessel);
        Ok(id)
    }

    /// Spawn a vessel with a terminal emulator attached.
    pub fn spawn_with_grid(&mut self, spec: VesselSpec) -> Result<(VesselId, SharedGrid)> {
        let (vessel, grid) = Vessel::spawn_with_grid(spec)?;
        let id = vessel.id().clone();
        self.vessels.insert(id.clone(), vessel);
        Ok((id, grid))
    }

    /// Take ownership of a vessel that was spawned elsewhere.
    ///
    /// Callers who need to configure a vessel beyond what [`spawn`](Self::spawn)
    /// offers — attaching adapter state, holding on to the grid — build it
    /// themselves and hand it over here, so ownership still ends up in one
    /// place.
    pub fn adopt(&mut self, vessel: Vessel) -> VesselId {
        let id = vessel.id().clone();
        self.vessels.insert(id.clone(), vessel);
        id
    }

    pub fn get(&self, id: &VesselId) -> Option<&Vessel> {
        self.vessels.get(id)
    }

    pub fn get_mut(&mut self, id: &VesselId) -> Option<&mut Vessel> {
        self.vessels.get_mut(id)
    }

    /// Remove a vessel from the registry, handing ownership to the caller.
    ///
    /// Dropping the returned vessel terminates it; keep it alive to keep it
    /// running.
    pub fn remove(&mut self, id: &VesselId) -> Option<Vessel> {
        self.vessels.remove(id)
    }

    /// Ids of every vessel, in creation order.
    ///
    /// [`VesselId`] sorts by creation time, so this is a stable ordering for a
    /// process table rather than `HashMap`'s arbitrary one.
    pub fn ids(&self) -> Vec<VesselId> {
        let mut ids: Vec<_> = self.vessels.keys().cloned().collect();
        ids.sort();
        ids
    }

    pub fn len(&self) -> usize {
        self.vessels.len()
    }

    pub fn is_empty(&self) -> bool {
        self.vessels.is_empty()
    }

    /// Vessels still running.
    pub fn running(&self) -> Vec<VesselId> {
        let mut ids: Vec<_> = self
            .vessels
            .iter()
            .filter(|(_, v)| v.is_running())
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort();
        ids
    }

    /// Remove and return every vessel that has finished.
    ///
    /// The daemon calls this to retire finished agents from the process table.
    /// It returns the exit reasons rather than discarding them, because "how
    /// did it end" is the part a supervisor has to report.
    pub fn reap_exited(&mut self) -> Vec<(VesselId, ExitReason)> {
        let finished: Vec<_> = self
            .vessels
            .iter()
            .filter_map(|(id, v)| v.try_exit().map(|r| (id.clone(), r)))
            .collect();

        let mut reaped: Vec<_> = finished
            .into_iter()
            .map(|(id, reason)| {
                self.vessels.remove(&id);
                (id, reason)
            })
            .collect();
        reaped.sort_by(|a, b| a.0.cmp(&b.0));
        reaped
    }

    /// Terminate every vessel and its process group.
    pub fn terminate_all(&mut self) {
        for vessel in self.vessels.values_mut() {
            let _ = vessel.terminate();
        }
        self.vessels.clear();
    }
}

impl std::fmt::Debug for VesselRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VesselRegistry")
            .field("count", &self.vessels.len())
            .field("running", &self.running().len())
            .finish()
    }
}
