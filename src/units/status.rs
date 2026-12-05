use crate::units::*;

#[derive(Clone, Eq, PartialEq, Hash, Debug)]
pub enum UnitStatus {
    NeverStarted,
    Starting,
    Stopping,
    Restarting,
    Started(StatusStarted),
    Stopped(StatusStopped, Vec<UnitOperationErrorReason>),
}

#[derive(Clone, Eq, PartialEq, Hash, Debug)]
pub enum StatusStarted {
    Running,
    WaitingForSocket,
}

#[derive(Clone, Eq, PartialEq, Hash, Debug)]
pub enum StatusStopped {
    StoppedFinal,
    StoppedUnexpected,
    /// Not started because a Condition*= didn't hold. Not an error.
    ConditionFailed,
}

impl UnitStatus {
    pub fn is_stopped(&self) -> bool {
        match self {
            UnitStatus::Stopped(_, _) => true,
            _ => false,
        }
    }
    /// Whether a unit that Requires= (and is ordered after) this one may start: it was
    /// started, or skipped because of its conditions, which isn't a failure.
    pub fn satisfies_requirement(&self) -> bool {
        self.is_started()
            || matches!(self, UnitStatus::Stopped(StatusStopped::ConditionFailed, _))
    }

    pub fn is_started(&self) -> bool {
        match self {
            UnitStatus::Started(_) => true,
            _ => false,
        }
    }
}
