// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Runs a synchronous base-proto Server as a channel endpoint.

use alloc::vec::Vec;

use base_abi::{MTOS_ERR_CANCELLED, MTOS_ERR_WOULD_BLOCK};
use base_proto::{MAX_MSIZE, Msg, ReqCtx, Server, decode, serve};
use mtoskrnl_ke_ts::Mutex;

use crate::{ChannelId, Endpoint, rerror};

struct Parked {
    chan: ChannelId,
    ctx: ReqCtx,
    req: Vec<u8>,
}

/// A built-in server behind a channel. Its state lock has rank 15: it may
/// call into msg (20) but not take process or namespace locks.
///
/// A request the server answers with MTOS_ERR_WOULD_BLOCK is parked, not
/// answered, and served again after every later request and every with():
/// that is how a pipe or console read waits for data.
pub struct Served<S>(Mutex<(S, Vec<Parked>)>);

impl<S> Served<S> {
    pub const fn new(s: S) -> Served<S> {
        Served(Mutex::new(15, (s, Vec::new())))
    }
}

impl<S: Server> Served<S> {
    /// Runs f on the server, then answers the parked requests f unblocked.
    pub fn with<R>(&self, f: impl FnOnce(&mut S) -> R) -> R {
        let mut g = self.0.lock();
        let r = f(&mut g.0);
        retry(&mut g);
        r
    }
}

fn blocked(reply: &[u8]) -> bool {
    matches!(decode(reply, MAX_MSIZE), Ok((_, Msg::Rerror { status: MTOS_ERR_WOULD_BLOCK, .. })))
}

// Answering one parked request can unblock another (a read frees room
// for a write), so go round until nothing moves.
fn retry<S: Server>(g: &mut (S, Vec<Parked>)) {
    let (s, parked) = g;
    loop {
        let mut moved = false;
        let mut i = 0;
        while i < parked.len() {
            let r = serve(s, parked[i].ctx, &parked[i].req);
            if blocked(&r) {
                i += 1;
                continue;
            }
            let p = parked.remove(i);
            let _ = crate::reply(p.chan, r);
            moved = true;
        }
        if !moved {
            return;
        }
    }
}

impl<S: Server + Send> Endpoint for Served<S> {
    fn request(&self, chan: ChannelId, ctx: ReqCtx, req: &[u8]) -> Option<Vec<u8>> {
        let mut g = self.0.lock();
        // A parked request being flushed settles before the Rflush (20A).
        if let Ok((_, Msg::Tflush { old_tag })) = decode(req, MAX_MSIZE) {
            if let Some(i) = g.1.iter().position(|p| p.chan == chan && p.ctx.tag == old_tag) {
                g.1.remove(i);
                let _ = crate::reply(chan, rerror(old_tag, MTOS_ERR_CANCELLED));
            }
        }
        let r = serve(&mut g.0, ctx, req);
        if blocked(&r) {
            g.1.push(Parked { chan, ctx, req: req.to_vec() });
            return None;
        }
        retry(&mut g);
        Some(r)
    }
}
