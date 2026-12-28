//! In place of `sessions` in a build that cannot persist them: there are
//! none.

use std::convert::Infallible;

use rda_base::rt::BoxFuture;
use rda_gateway::shard::task::ShardOptions;
use rda_rt::tokio::Cancellation;

use super::super::reshard::{Generation, Launcher, Leasing};
use super::shards::{Flow, Shards};
use crate::config::ShardRange;

pub(super) type SessionEvent = Infallible;

pub(super) enum Sessions {}

impl Sessions {
    pub(super) fn continue_generation(&self) -> u64 {
        match *self {}
    }

    pub(super) fn resuming(&self) -> usize {
        match *self {}
    }

    pub(super) fn configure(&mut self, _: u32, _: &mut ShardOptions) {
        match *self {}
    }

    pub(super) async fn next(&mut self) -> SessionEvent {
        match *self {}
    }

    pub(super) fn take(&mut self, _: ShardRange, _: u64, _: &Cancellation) {
        match *self {}
    }

    pub(super) fn take_again(&self, _: u32, _: u64, _: &Launcher) {
        match *self {}
    }

    pub(super) fn leasing(&self, _: &Cancellation) -> Leasing {
        match *self {}
    }

    pub(super) fn replace(&mut self, _: &mut Generation) {
        match *self {}
    }

    pub(super) fn cut_over(&mut self) -> Option<BoxFuture<'static, ()>> {
        match *self {}
    }

    pub(super) fn discard_held(&mut self) -> Option<BoxFuture<'static, ()>> {
        match *self {}
    }

    pub(super) fn stop(&mut self) {
        match *self {}
    }

    pub(super) async fn finish(self, _: bool) {
        match self {}
    }
}

impl Shards {
    pub(super) fn session(&mut self, event: SessionEvent) -> Flow {
        match event {}
    }
}
