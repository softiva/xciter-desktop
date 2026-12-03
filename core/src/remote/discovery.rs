//! Finding other devices on the network (mDNS) and noticing when they come and go.

use super::*;

impl Remote {
    /// Finding other devices is Pro's (like sharing): off, nothing is browsed and nothing is shown; pairings are kept for when it comes back.
    pub fn set_enabled(self: &Arc<Self>, on: bool) {
        lock(&self.state).wanted = on;
        if on {
            self.start();
            self.watch_network();
        } else {
            self.stop();
        }
    }

    /// Starts looking. If the system will not (no network service, a refused socket) it says so and tries again later, again and again with
    /// longer waits, for as long as finding devices is wanted.
    pub(super) fn start(self: &Arc<Self>) {
        let epoch = {
            let mut state = lock(&self.state);
            if state.running {
                return;
            }
            state.running = true;
            state.started = Some(Instant::now());
            state.epoch += 1;
            state.epoch
        };
        let fail = |daemon: Option<ServiceDaemon>| {
            if let Some(daemon) = daemon {
                let _ = daemon.shutdown();
            }
            let failures = {
                let mut state = lock(&self.state);
                state.running = false;
                state.failures += 1;
                state.failures
            };
            self.changed();
            self.retry_later(failures);
        };
        let Ok(daemon) = ServiceDaemon::new() else {
            fail(None);
            return;
        };
        let Ok(events) = daemon.browse(SERVICE) else {
            fail(Some(daemon));
            return;
        };
        lock(&self.state).failures = 0;
        *lock(&self.daemon) = Some(daemon);
        let me = self.clone();
        thread::Builder::new()
            .name("xciter-find".into())
            .spawn(move || {
                while let Ok(event) = events.recv() {
                    if !me.looking(epoch) {
                        break;
                    }
                    match event {
                        ServiceEvent::ServiceResolved(info) => me.found(&info),
                        ServiceEvent::ServiceRemoved(_, fullname) => me.lost(&fullname),
                        _ => {}
                    }
                }
            })
            .ok();
        // After a while with nothing found the card says so instead of "Looking": tell the window when that is.
        let me = self.clone();
        thread::Builder::new()
            .name("xciter-find-wait".into())
            .spawn(move || {
                thread::sleep(LOOK_FOR);
                if me.looking(epoch) {
                    me.changed();
                }
            })
            .ok();
        self.changed();
        // A computer that sleeps or quits does not always say goodbye, so devices are checked now and then.
        let me = self.clone();
        thread::Builder::new()
            .name("xciter-heartbeat".into())
            .spawn(move || loop {
                thread::sleep(Duration::from_secs(15));
                if !me.looking(epoch) {
                    break;
                }
                me.heartbeat();
            })
            .ok();
    }

    /// A device announced itself; if it is paired and new or changed, its library is read again.
    fn found(self: &Arc<Self>, info: &mdns_sd::ServiceInfo) {
        let Some(id) = info.get_property_val_str("id").map(str::to_string) else {
            return;
        };
        if id == self.own_id {
            return;
        }
        let name = info
            .get_fullname()
            .strip_suffix(&format!(".{SERVICE}"))
            .unwrap_or(info.get_fullname())
            .to_string();
        let port = info.get_port();
        let mut addresses: Vec<(Ipv4Addr, u16)> = info
            .get_addresses_v4()
            .into_iter()
            .filter(|a| !a.is_loopback() && !a.is_link_local() && !a.is_unspecified())
            .map(|a| (*a, port))
            .collect();
        addresses.sort();
        let found = Nearby {
            id: id.clone(),
            name,
            addresses,
        };
        let paired = {
            let mut state = lock(&self.state);
            let new = state.nearby.get(&id) != Some(&found);
            state.nearby.insert(id.clone(), found);
            new && state.paired.iter().any(|h| h.id == id)
        };
        self.changed();
        if paired {
            let again = self.clone();
            thread::spawn(move || again.connect(&id));
        }
    }

    /// A device said goodbye: it is no longer nearby or online.
    fn lost(&self, fullname: &str) {
        let mut state = lock(&self.state);
        let name = fullname
            .strip_suffix(&format!(".{SERVICE}"))
            .unwrap_or(fullname)
            .to_string();
        if let Some(id) = state
            .nearby
            .values()
            .find(|n| n.name == name)
            .map(|n| n.id.clone())
        {
            state.nearby.remove(&id);
            state.online.remove(&id);
            state.address.remove(&id);
        }
        drop(state);
        self.changed();
    }

    /// Stops looking and forgets what was found; the pairings stay.
    pub(super) fn stop(&self) {
        let mut state = lock(&self.state);
        if !state.running {
            // Not looking, perhaps because starting failed: the card may still need to change (to "off").
            drop(state);
            self.changed();
            return;
        }
        state.running = false;
        state.nearby.clear();
        state.online.clear();
        state.address.clear();
        state.pairing = None;
        drop(state);
        if let Some(daemon) = lock(&self.daemon).take() {
            let _ = daemon.shutdown();
        }
        self.changed();
    }

    /// Whether this look (by its number) is still the current one.
    fn looking(&self, epoch: u64) -> bool {
        let state = lock(&self.state);
        state.running && state.epoch == epoch
    }

    /// Tries to start looking again after a wait that grows with every failure in a row, while finding devices is wanted.
    fn retry_later(self: &Arc<Self>, failures: u32) {
        {
            let mut state = lock(&self.state);
            if state.retrying {
                return;
            }
            state.retrying = true;
        }
        let wait = retry_delay(
            failures.saturating_sub(1),
            Duration::from_secs(2),
            Duration::from_secs(30),
        );
        let me = self.clone();
        thread::Builder::new()
            .name("xciter-find-retry".into())
            .spawn(move || {
                thread::sleep(wait);
                let again = {
                    let mut state = lock(&me.state);
                    state.retrying = false;
                    state.wanted && !state.running
                };
                if again {
                    me.start();
                }
            })
            .ok();
    }

    /// A change of network (Wi-Fi joined or left, a cable, a VPN) makes the old look useless: it starts over when the address changes, and
    /// waits while there is no network at all.
    fn watch_network(self: &Arc<Self>) {
        {
            let mut state = lock(&self.state);
            if state.watching {
                return;
            }
            state.watching = true;
        }
        let me = self.clone();
        thread::Builder::new()
            .name("xciter-network".into())
            .spawn(move || {
                let mut last = local_address();
                loop {
                    thread::sleep(Duration::from_secs(5));
                    {
                        let mut state = lock(&me.state);
                        if !state.wanted {
                            state.watching = false;
                            break;
                        }
                    }
                    let now = local_address();
                    if now == last {
                        continue;
                    }
                    last = now;
                    me.stop();
                    if now.is_some() {
                        me.start();
                    }
                }
            })
            .ok();
    }

    pub(super) fn heartbeat(self: &Arc<Self>) {
        let hosts: Vec<String> = {
            let state = lock(&self.state);
            state
                .nearby
                .keys()
                .filter(|id| state.paired.iter().any(|h| h.id == **id))
                .cloned()
                .collect()
        };
        for id in hosts {
            let online = lock(&self.state).online.contains(&id);
            if !online {
                self.connect(&id);
                continue;
            }
            match self.get(&id, "/info") {
                Ok(body) => {
                    let version = serde_json::from_slice::<serde_json::Value>(&body)
                        .ok()
                        .and_then(|v| v["libraryVersion"].as_u64())
                        .unwrap_or(0);
                    let stale = {
                        let mut state = lock(&self.state);
                        let old = state.versions.insert(id.clone(), version);
                        old != Some(version)
                    };
                    if stale {
                        self.connect(&id);
                    }
                }
                Err(_) => {
                    let mut state = lock(&self.state);
                    state.online.remove(&id);
                    state.address.remove(&id);
                    drop(state);
                    self.changed();
                }
            }
        }
    }
}

/// This computer's address on the network it would use to reach the others, or `None` without one. Nothing is sent: a socket is only asked
/// which address it would use for the mDNS group.
fn local_address() -> Option<Ipv4Addr> {
    let socket = std::net::UdpSocket::bind(("0.0.0.0", 0)).ok()?;
    socket.connect(("224.0.0.251", 5353)).ok()?;
    match socket.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(address) if !address.is_unspecified() && !address.is_loopback() => {
            Some(address)
        }
        _ => None,
    }
}
