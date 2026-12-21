//! Lumen's sensor service (D130) and its dev check.
//!
//! `sensors serve`: gives the shell (and only the shell, by its uid) the light on glass (D121) on a socket; the
//! sensor is on only while the shell is connected. `sensors probe [N]`: prints which source this phone has and N
//! readings (dev check on the phone: `cargo xtask run sensors -- probe`).

use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};

use sensors::light;

/// The shell connects here.
const SOCKET: &str = "/dev/lumen/sensors/light";
const RATE: u32 = 30;
/// Smoothing per reading at `RATE` (about 0.15 s): the light glides, a hand's tremor does not show.
const SMOOTH: f32 = 0.2;
/// The design's light, as the renderer's `LIGHT` (render is not linked here).
const REST: [f32; 2] = [-0.45, -0.893];

fn main() {
    let mut args = std::env::args().skip(1);
    let r = match args.next().as_deref() {
        Some("serve") => serve(),
        Some("probe") => probe(args.next().and_then(|a| a.parse().ok()).unwrap_or(30)),
        _ => Err("usage: sensors serve | probe [N]".into()),
    };
    if let Err(e) = r {
        // On stdout: init logs a service's output (its stderr is not kept).
        println!("sensors  {e}");
        std::process::exit(1);
    }
}

fn probe(n: usize) -> Result<(), String> {
    let mut m = sensors::open(RATE)?;
    println!("sensors: {}", m.name());
    let t = std::time::Instant::now();
    for _ in 0..n {
        let [x, y, z] = m.next()?;
        let [lx, ly] = light::from_gravity([x, y, z], REST);
        println!("{:7.3} s  {x:7.3} {y:7.3} {z:7.3}  light {lx:6.3} {ly:6.3}", t.elapsed().as_secs_f32());
    }
    Ok(())
}

fn serve() -> Result<(), String> {
    let mut m = sensors::open(RATE)?;
    m.set_active(false)?;
    println!("sensors  {}", m.name());
    let _ = std::fs::remove_file(SOCKET);
    let listener = UnixListener::bind(SOCKET).map_err(|e| format!("{SOCKET}: {e}"))?;
    // Anyone may knock; only the shell's uid is answered (below).
    std::fs::set_permissions(SOCKET, std::os::unix::fs::PermissionsExt::from_mode(0o666))
        .map_err(|e| format!("{SOCKET}: {e}"))?;
    loop {
        let (client, _) = listener.accept().map_err(|e| format!("accept: {e}"))?;
        // Only the shell: no other program learns how the phone moves (D90).
        match lsys::peer_cred(client.as_raw_fd()) {
            Ok(c) if c.uid == lsys::ids::SHELL => {}
            Ok(c) => {
                println!("sensors  uid {} refused", c.uid);
                continue;
            }
            Err(e) => {
                println!("sensors  a client without credentials: {e}");
                continue;
            }
        }
        m.set_active(true)?;
        println!("sensors  on: the light goes to the shell");
        let r = feed(&mut *m, client);
        m.set_active(false)?;
        println!("sensors  off");
        if let Err(e) = r {
            println!("sensors  {e}");
        }
    }
}

/// Sends the light to one client until it goes away.
fn feed(m: &mut dyn sensors::Motion, mut client: UnixStream) -> Result<(), String> {
    client.set_nonblocking(true).map_err(|e| e.to_string())?;
    let mut g = m.next()?;
    let mut sent: Option<[f32; 2]> = None;
    // What of the last record the socket did not take yet: finished before a new one starts, so the shell
    // always reads whole records.
    let mut rest: Vec<u8> = vec![];
    loop {
        let [x, y, z] = m.next()?;
        g = [g[0] + (x - g[0]) * SMOOTH, g[1] + (y - g[1]) * SMOOTH, g[2] + (z - g[2]) * SMOOTH];
        let l = light::from_gravity(g, REST);
        if rest.is_empty() && sent.is_none_or(|s| light::turn(s, l) > light::step(g)) {
            rest = light::encode(l).to_vec();
            sent = Some(l);
        }
        while !rest.is_empty() {
            match client.write(&rest) {
                Ok(0) => return Ok(()),
                Ok(n) => drop(rest.drain(..n.min(rest.len()))),
                // The shell is busy: the rest goes with a later reading.
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => return Ok(()),
            }
        }
        // The shell says nothing; its end closing is how it says it no longer wants the light.
        let mut b = [0u8; 1];
        match client.read(&mut b) {
            Ok(0) => return Ok(()),
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            Ok(_) | Err(_) => return Ok(()),
        }
    }
}
