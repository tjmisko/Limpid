Put questions that need the user's answer under a `## Questions` heading as a numbered list; give suggested answers as nested `- ` items.

## Redeploy

`./install.sh` rebuilds and installs `limpid`, `limpid-core`, and
`limpid-view` into `${PREFIX:-$HOME/.local}/bin`. Needs Cargo, Git and a C
compiler.

It then has the running viewer save, send and close every open page and exit,
so the next `limpid` open starts the new one. A viewer that cannot save a page
stays open and the script says so. Don't tell the user to do any of this by hand.

## Checks

GitHub runs the checks on every push and pull request. `scripts/check` runs
the same ones on the Commodore hosts at once, before a push. For one check,
name it: `scripts/check macos-test`.

## Pull requests

Every pull request body has a `## Review focus` section in the format of
`.github/pull_request_template.md`. `gh pr create --body` skips the template,
so add it yourself. List every changed file under `### Core` or
`### Peripheral`, one bullet each: the repo-relative path in backticks, then
" — " and one short sentence on what you were trying to get done in that file,
not what the diff does. Core is the files whose logic must be right, usually 1
to 5, most important first. A large generated or vendored set may be one glob
bullet.
