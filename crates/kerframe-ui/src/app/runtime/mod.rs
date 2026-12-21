//! Runtime cycle: bootstrap, update coordinator, subscriptions and view composition.

use super::*;

mod boot;
pub(crate) mod subscriptions;
pub(crate) mod update;
mod view;
