# limpid-web security prototype (#22)

A throwaway program that checks whether WebKitGTK 6 can enforce the security
rules in #21. It is not part of the Limpid workspace: its own `[workspace]`
table keeps it out, so `limpid` and `limpid-view` never see its dependencies.
Do not merge it.

Tested with WebKitGTK 2.54.3 and GTK 4.22.5 on Fedora Asahi (aarch64), under
Hyprland.

## Files

- `src/main.rs`: the program. It serves local pages from `limpid-page://pN/`,
  where `pN` stands for the page's folder. It adds the #21 Content-Security-Policy to every
  local response and stops navigations in `decide-policy`, `create` and the
  response decision. It reads results through an isolated world.
- `pages/site/`: the local test pages, one per question (`q1.html` to
  `q5.html`, `q3-meta.html`), with hidden files and symlinks to escape through.
- `pages/outside/`: a folder that no page may read.
- `pages/web/`: the website pages, served by `server.py`.
- `server.py`: two logging web servers. 127.0.0.1:18722 is the website, and
  localhost:18723 is another site, the target of every escape attempt.
  Every request either server receives goes into the log.
- `run.sh`: runs the program once and copies the server log beside its
  output, in `target/logs/NAME/`.
- `bench.sh`: question 6.

## Running

```
cargo build --release
python3 server.py target/logs/server.log &
./run.sh q1 --decoy pages/outside pages/site/q1.html
./run.sh q1-no-csp --no-csp --decoy pages/outside pages/site/q1.html
./run.sh q2 pages/site/q2.html
./run.sh q2-control --no-csp --no-guard pages/site/q2.html
./run.sh q3-guard-no-csp --no-csp pages/site/q3.html
./run.sh q3-popups-no-csp --no-csp --allow-popups pages/site/q3.html
./run.sh q3-meta-no-csp --no-csp pages/site/q3-meta.html
./run.sh q3-web --timeout 8000 'http://127.0.0.1:18722/q3-web.html'
./run.sh q4 --isolated pages/site/q4.html
./run.sh q4-control --main-world-control pages/site/q4.html
./run.sh q5 --separate --timeout 20000 pages/site/q5.html 'http://127.0.0.1:18722/q5.html?role=writer'
./bench.sh 5
```

Options: `--no-csp` drops the policy header, so only the scheme handler
and the navigation checks remain. `--no-guard` lets every navigation through.
Together they make the control runs, which show that the attempts do reach
the server when nothing stops them. The program sets its window class to
`limpid-test`, which a compositor rule can send to a hidden workspace.

`results/` holds the output of the runs above, from 2026-12-16, as quoted on #22.
