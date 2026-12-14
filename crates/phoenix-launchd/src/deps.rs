use crate::clock::{Clock, SystemClock};
use crate::host::{Host, SystemHost};
use crate::identity::{HttpProbe, IdentityProbe};
use crate::launchctl::{Launchctl, Signaller, SystemLaunchctl, SystemSignaller};

/// Every effect the restart state machines perform on the host.
pub struct Deps<'a> {
    pub launchctl: &'a dyn Launchctl,
    pub signaller: &'a dyn Signaller,
    pub clock: &'a dyn Clock,
    pub identity: &'a dyn IdentityProbe,
    pub host: &'a dyn Host,
}

/// Owned real implementations; borrow them as [`Deps`] with [`System::deps`].
pub struct System {
    launchctl: SystemLaunchctl,
    signaller: SystemSignaller,
    clock: SystemClock,
    identity: HttpProbe,
    host: SystemHost,
}

impl System {
    #[must_use]
    pub fn new() -> Self {
        Self {
            launchctl: SystemLaunchctl,
            signaller: SystemSignaller,
            clock: SystemClock::new(),
            identity: HttpProbe,
            host: SystemHost,
        }
    }

    #[must_use]
    pub fn deps(&self) -> Deps<'_> {
        Deps {
            launchctl: &self.launchctl,
            signaller: &self.signaller,
            clock: &self.clock,
            identity: &self.identity,
            host: &self.host,
        }
    }
}

impl Default for System {
    fn default() -> Self {
        Self::new()
    }
}
