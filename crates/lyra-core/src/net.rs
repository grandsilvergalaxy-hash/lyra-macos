//! What Lyra's HTTP clients tell each other about dead connections.
//!
//! A connection kept open for the next request can die without either end hearing of it: Wi-Fi
//! reconnects, a laptop sleeps, a phone hotspot forgets its connections. The next request on it
//! waits for an answer that never comes. They all die together, so once one is found dead or the
//! network link went down, every client opens new connections instead of trying its old ones.
//!
//! [`ask`] sends a request that way. It needs an agent built with [`connector`].

use std::cell::Cell;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, DefaultConnector, NextTimeout, Transport,
};

/// How long a request on a kept connection may go unanswered before it is sent again on a new one.
pub const FIRST_ANSWER: Duration = Duration::from_secs(2);

static STATE: Mutex<State> = Mutex::new(State {
    last_dead: None,
    links: None,
});

struct State {
    last_dead: Option<Instant>,
    /// [`link_changes`] when a request last asked.
    links: Option<u64>,
}

impl State {
    fn usable_idle_age(&mut self, most: Duration, links: u64) -> Duration {
        if self.links.replace(links).is_some_and(|seen| seen != links) {
            self.last_dead = Some(Instant::now());
        }
        self.last_dead.map_or(most, |at| at.elapsed().min(most))
    }
}

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// How often this computer's network adapters went up or down since it started. Always 0 where
/// the system doesn't say. Virtual links (containers, VPNs) come and go without the network
/// failing, and have no `device`.
fn link_changes() -> u64 {
    std::fs::read_dir("/sys/class/net")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|link| link.path().join("device").exists())
        .filter_map(|link| std::fs::read_to_string(link.path().join("carrier_changes")).ok())
        .filter_map(|count| count.trim().parse::<u64>().ok())
        .sum()
}

/// A connection stopped answering.
pub fn found_dead() {
    state().last_dead = Some(Instant::now());
}

/// How long ago a kept connection may last have been used: up to `most`, but only since the
/// network last failed.
fn usable_idle_age(most: Duration) -> Duration {
    let links = link_changes();
    state().usable_idle_age(most, links)
}

thread_local! {
    /// The repeatable request this thread is sending.
    static ASKING: Cell<Option<Asking>> = const { Cell::new(None) };
    /// The longest silence this thread accepts while it reads a body.
    static SILENCE: Cell<Option<Duration>> = const { Cell::new(None) };
}

#[derive(Clone, Copy)]
struct Asking {
    /// How long ago its connection may last have been used.
    most_idle: Duration,
    /// How long a kept connection may leave it unanswered.
    answer_within: Duration,
}

/// Runs `run` with `key` set to `value` on this thread.
fn with<V: Copy, T>(
    key: &'static std::thread::LocalKey<Cell<V>>,
    value: V,
    run: impl FnOnce() -> T,
) -> T {
    struct Reset<V: Copy + 'static>(&'static std::thread::LocalKey<Cell<V>>, V);
    impl<V: Copy> Drop for Reset<V> {
        fn drop(&mut self) {
            self.0.set(self.1);
        }
    }
    let _reset = Reset(key, key.replace(value));
    run()
}

/// Sends a request that is safe to repeat, on a connection used within `most_idle` if there is
/// one. If that one turns out dead, sends it once more on a new connection. A new connection
/// keeps the agent's own time limits, so a slow network is never mistaken for a dead one.
///
/// Nothing here goes through ureq's request-level configuration: a request that has one makes
/// ureq build its TLS setup again for every connection.
pub fn ask<T>(
    most_idle: Duration,
    send: impl FnMut() -> Result<T, ureq::Error>,
) -> Result<T, ureq::Error> {
    ask_within(FIRST_ANSWER, most_idle, send)
}

fn ask_within<T>(
    answer_within: Duration,
    most_idle: Duration,
    mut send: impl FnMut() -> Result<T, ureq::Error>,
) -> Result<T, ureq::Error> {
    let asking = |most_idle| {
        Some(Asking {
            most_idle,
            answer_within,
        })
    };
    match with(&ASKING, asking(most_idle), &mut send) {
        Err(ureq::Error::Io(e)) if e.get_ref().is_some_and(|e| e.is::<Dead>()) => {
            with(&ASKING, asking(Duration::ZERO), send)
        }
        result => result,
    }
}

/// Reads part of a body whose connection rested, for example during a pause, and may have died
/// meanwhile: silence longer than `silence` is an error.
pub fn read_rested<T>(silence: Duration, read: impl FnOnce() -> T) -> T {
    with(&SILENCE, Some(silence), read)
}

/// A kept connection closed, failed or stayed silent before answering.
#[derive(Debug, thiserror::Error)]
#[error("the kept connection was dead")]
struct Dead;

fn dead() -> ureq::Error {
    ureq::Error::Io(std::io::Error::other(Dead))
}

/// ureq's own connector, with connections that know when they are being reused.
pub fn connector() -> impl Connector {
    DefaultConnector::new().chain(Watch)
}

#[derive(Debug)]
struct Watch;

impl<In: Transport> Connector<In> for Watch {
    type Out = Watched<In>;

    fn connect(
        &self,
        _: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        Ok(chained.map(|inner| Watched {
            inner,
            kept: None,
            asked: None,
        }))
    }
}

#[derive(Debug)]
struct Watched<T> {
    inner: T,
    /// When it was returned to the pool, if nothing was received since.
    kept: Option<Instant>,
    /// When the request now waiting on a kept connection was sent.
    asked: Option<Instant>,
}

impl<T: Transport> Watched<T> {
    /// Runs one step of a request. On a kept connection that has yet to answer, only for what is
    /// left of [`Asking::answer_within`].
    fn step<R>(
        &mut self,
        mut timeout: NextTimeout,
        run: impl FnOnce(&mut T, NextTimeout) -> Result<R, ureq::Error>,
    ) -> Result<R, ureq::Error> {
        let Some(asking) = ASKING.get().filter(|_| self.kept.is_some()) else {
            return run(&mut self.inner, timeout);
        };
        let asked = *self.asked.get_or_insert_with(Instant::now);
        let left = asking.answer_within.saturating_sub(asked.elapsed());
        if left.is_zero() {
            found_dead();
            return Err(dead());
        }
        let own_limit = *timeout.after <= left;
        if !own_limit {
            timeout.after = left.into();
        }
        match run(&mut self.inner, timeout) {
            Err(e @ ureq::Error::Timeout(_)) if own_limit => Err(e),
            Err(ureq::Error::Io(_) | ureq::Error::Timeout(_)) => {
                found_dead();
                Err(dead())
            }
            result => result,
        }
    }
}

impl<T: Transport> Transport for Watched<T> {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.inner.buffers()
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.step(timeout, |inner, timeout| {
            inner.transmit_output(amount, timeout)
        })
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        if self.kept.is_none()
            && let Some(silence) = SILENCE.get()
        {
            let mut timeout = timeout.for_read();
            let shorter = silence < *timeout.after;
            if shorter {
                timeout.after = silence.into();
                timeout.reason = ureq::Timeout::PerRead;
                timeout.per_read = None;
            }
            let got = self.inner.await_input(timeout);
            if shorter && matches!(got, Err(ureq::Error::Timeout(_))) {
                found_dead();
            }
            return got;
        }
        let got = self.step(timeout, |inner, timeout| inner.await_input(timeout))?;
        // Closed while it was idle. That happens on a working network too.
        if !got && self.kept.is_some() && ASKING.get().is_some() {
            return Err(dead());
        }
        self.kept = None;
        self.asked = None;
        Ok(got)
    }

    /// ureq asks this when a response is finished, before it keeps the connection, and again
    /// before it uses the connection for another request.
    fn is_open(&mut self) -> bool {
        self.asked = None;
        if let Some(since) = self.kept {
            let most = ASKING.get().map_or(Duration::MAX, |a| a.most_idle);
            if since.elapsed() >= usable_idle_age(most) {
                return false;
            }
        } else {
            self.kept = Some(Instant::now());
        }
        self.inner.is_open()
    }

    fn is_tls(&self) -> bool {
        self.inner.is_tls()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc;

    /// Short enough for a test, long enough for a busy machine.
    const LIMIT: Duration = Duration::from_millis(300);

    fn read_request(socket: &TcpStream) -> bool {
        let mut lines = BufReader::new(socket.try_clone().unwrap()).lines();
        loop {
            match lines.next() {
                Some(Ok(line)) if line.is_empty() => return true,
                Some(Ok(_)) => {}
                _ => return false,
            }
        }
    }

    fn answer(mut socket: &TcpStream) {
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            .unwrap();
    }

    /// Runs `serve` on the connections made to the returned URL.
    fn server(serve: impl FnOnce(TcpListener) + Send + 'static) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        std::thread::spawn(move || serve(listener));
        url
    }

    fn agent() -> ureq::Agent {
        ureq::Agent::with_parts(
            ureq::Agent::config_builder()
                .timeout_recv_response(Some(Duration::from_secs(5)))
                .build(),
            connector(),
            ureq::unversioned::resolver::DefaultResolver::default(),
        )
    }

    /// What one test finds dead rules out the connections of the others.
    fn alone() -> MutexGuard<'static, ()> {
        static ALONE: Mutex<()> = Mutex::new(());
        ALONE.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The body, and how many times the request was sent.
    fn get(agent: &ureq::Agent, url: &str) -> (Result<String, ureq::Error>, usize) {
        let mut sent = 0;
        let body = ask_within(LIMIT, MOST, || {
            sent += 1;
            agent.get(url).call()
        })
        .and_then(|mut response| response.body_mut().read_to_string());
        (body, sent)
    }

    #[test]
    fn a_dead_kept_connection_costs_one_short_wait() {
        let _alone = alone();
        let url = server(|listener| {
            let mut open = Vec::new();
            // Answers only the first request on each connection.
            while let Ok((socket, _)) = listener.accept() {
                read_request(&socket);
                answer(&socket);
                open.push(socket);
            }
        });
        let agent = agent();
        assert_eq!(get(&agent, &url).0.unwrap(), "ok");
        let began = Instant::now();
        let (body, sent) = get(&agent, &url);
        let took = began.elapsed();
        assert_eq!((body.unwrap().as_str(), sent), ("ok", 2));
        assert!(took >= LIMIT && took < LIMIT * 5, "waited {took:?}");
    }

    #[test]
    fn a_slow_answer_on_a_new_connection_is_waited_for() {
        let _alone = alone();
        let url = server(|listener| {
            let (socket, _) = listener.accept().unwrap();
            read_request(&socket);
            std::thread::sleep(LIMIT * 3);
            answer(&socket);
        });
        let (body, sent) = get(&agent(), &url);
        assert_eq!((body.unwrap().as_str(), sent), ("ok", 1));
    }

    #[test]
    fn a_slow_server_gets_the_full_time_after_one_repeat() {
        let _alone = alone();
        let url = server(|listener| {
            let mut open = Vec::new();
            for wait in [Duration::ZERO, LIMIT * 3] {
                let (socket, _) = listener.accept().unwrap();
                read_request(&socket);
                std::thread::sleep(wait);
                answer(&socket);
                open.push(socket);
            }
        });
        let agent = agent();
        assert_eq!(get(&agent, &url).0.unwrap(), "ok");
        let (body, sent) = get(&agent, &url);
        assert_eq!((body.unwrap().as_str(), sent), ("ok", 2));
    }

    #[test]
    fn a_connection_idle_for_too_long_is_replaced() {
        let _alone = alone();
        let (seen, connections) = mpsc::channel();
        let url = server(move |listener| {
            let mut open = Vec::new();
            while let Ok((socket, _)) = listener.accept() {
                let _ = seen.send(());
                read_request(&socket);
                answer(&socket);
                open.push(socket);
            }
        });
        let agent = agent();
        let get = || {
            let mut response = ask(Duration::from_millis(50), || agent.get(&url).call()).unwrap();
            response.body_mut().read_to_string().unwrap()
        };
        assert_eq!(get(), "ok");
        std::thread::sleep(Duration::from_millis(80));
        let began = Instant::now();
        assert_eq!(get(), "ok");
        assert!(began.elapsed() < LIMIT, "tried the old connection");
        assert_eq!(connections.try_iter().count(), 2);
    }

    #[test]
    fn a_rested_connection_may_not_stay_silent_for_long() {
        let _alone = alone();
        let (release, released) = mpsc::channel::<()>();
        let url = server(move |listener| {
            let (mut socket, _) = listener.accept().unwrap();
            read_request(&socket);
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nok")
                .unwrap();
            let _ = released.recv();
        });
        let mut body = agent().get(&url).call().unwrap().into_body().into_reader();
        let mut out = [0; 9];
        std::io::Read::read_exact(&mut body, &mut out[..2]).unwrap();
        let began = Instant::now();
        let silent = read_rested(LIMIT, || std::io::Read::read(&mut body, &mut out));
        assert!(silent.is_err());
        assert!(began.elapsed() < LIMIT * 5);
        drop(release);
    }

    #[test]
    fn a_plain_request_is_never_repeated_or_cut_short() {
        let _alone = alone();
        let (seen, requests) = mpsc::channel();
        let url = server(move |listener| {
            let (socket, _) = listener.accept().unwrap();
            for wait in [Duration::ZERO, LIMIT * 3] {
                if !read_request(&socket) {
                    return;
                }
                seen.send(()).unwrap();
                std::thread::sleep(wait);
                answer(&socket);
            }
        });
        let agent = agent();
        assert_eq!(get(&agent, &url).0.unwrap(), "ok");
        // For example a library edit: it does not go through `ask`.
        let mut response = agent.post(&url).send_empty().unwrap();
        assert_eq!(response.body_mut().read_to_string().unwrap(), "ok");
        assert_eq!(requests.try_iter().count(), 2);
    }

    const MOST: Duration = Duration::from_secs(90);

    #[test]
    fn a_dead_connection_rules_out_the_ones_kept_before_it() {
        let mut state = State {
            last_dead: None,
            links: None,
        };
        assert_eq!(state.usable_idle_age(MOST, 6), MOST);
        state.last_dead = Some(Instant::now());
        std::thread::sleep(Duration::from_millis(20));
        let age = state.usable_idle_age(MOST, 6);
        assert!(age >= Duration::from_millis(20) && age < MOST, "{age:?}");
        assert_eq!(
            state.usable_idle_age(Duration::from_millis(5), 6),
            Duration::from_millis(5)
        );
    }

    #[test]
    fn a_link_change_rules_out_every_kept_connection() {
        let mut state = State {
            last_dead: None,
            links: None,
        };
        assert_eq!(state.usable_idle_age(MOST, 6), MOST, "nothing to compare");
        assert_eq!(state.usable_idle_age(MOST, 6), MOST);
        assert!(state.usable_idle_age(MOST, 8) < Duration::from_secs(1));
    }
}
