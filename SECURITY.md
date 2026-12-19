# Security

Lumen is built to hold against an attacker with unlimited, automated bug finding. Reports are welcome and
taken seriously.

## Reporting a problem

Please report in private first: on GitHub open the repository's **Security** tab and choose **Report a
vulnerability**. Do not open a public issue for something that can be used against a phone.

Say what you found, where (file or program), and how to trigger it. A test that fails is the best report.

## What counts

- A sandboxed app reaching a file, device, process or network it was not handed.
- Anything that reads the user's data without the PIN, or learns the PIN faster than the guess limit allows.
- A crash or wrong behaviour of a system program caused by data from an app, a file of another partition, the
  USB link or the network.
- An unsigned or changed image, app or update being accepted.
- A way for a card or USB disk to stand in for the phone's own storage.

## What to know

- Lumen is early: [docs/AUDIT.md](docs/AUDIT.md) lists the open findings we already know of. A report that
  matches one is still useful if it adds a way to trigger it.
- Developer builds carry an open USB link by design; release builds do not. Report against release behaviour.
- The phone maker's own drivers and firmware are outside what Lumen can fix, but tell us: Lumen can often
  narrow who may reach them.
