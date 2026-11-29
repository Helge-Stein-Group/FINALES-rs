# Security policy

## Supported versions

Fixes are made on `main` and released as a new version. Only the newest
release receives them; there are no maintained older branches. Before
reporting, please check that the problem is present in the newest release
or on `main`.

## Reporting a vulnerability

Please report privately, not in a public issue or pull request:

1. Open <https://github.com/Helge-Stein-Group/FINALES-rs/security/advisories/new>
   (the repository's *Security* tab, *Report a vulnerability*).
2. Say what an attacker can do, which version or commit you looked at,
   and how to reproduce it: the request, file or steps, as small as you
   can make them.

If you cannot use GitHub's form, write to the maintainers named in
`AUTHORS.md` and ask for a private channel before sending details.

## What to expect

* An acknowledgement within a week.
* An assessment, and a plan if we agree it is a vulnerability, within
  three weeks. We will tell you if we see it differently, and why.
* A fix in a new release, with credit to you in the release notes unless
  you prefer otherwise. Please give us the time to release it before you
  publish; we aim for 90 days at most.

## Scope

finales-rs is meant to run inside an institute, behind a reverse proxy
that provides TLS, for accounts given to colleagues and instruments. The
README's *Security* section says what the server does and does not
protect. Reports that the server speaks plain HTTP, or that every account
can read all requests and results, describe that design and are not
vulnerabilities; anything that lets an account do more than that, or lets
someone without an account in, is.
