# Security policy

## Reporting a vulnerability

Please report security problems privately through GitHub: open the
repository's **Security** tab and choose **Report a vulnerability**. Do not
open a public issue, pull request or discussion for a security problem.

Include what you found, how to reproduce it, the sparrowed version
(`sparrowed status`) and the guest image version. You will get an answer
within 7 days.

## Supported versions

Only the latest **stable** release gets security fixes. Sparrowed updates
itself: guest image fixes download automatically and apply on the next engine
start; app updates install with `sparrowed update`.

## How fast fixes ship

| Severity | Released within | Path |
| --- | --- | --- |
| Critical, or listed in CISA KEV, in a reachable component | 72 hours | End-to-end tests, then straight to stable |
| High | 7 days | Beta for 24 hours, then stable |
| Medium or Low | Next monthly release | Beta, then stable |

Every update is signed (minisign, Ed25519) and checked for its signature,
sha256, expiry and version before it is installed. See `docs/ARCHITECTURE.md`
(Security and releases) for the full design, and `security/triage.toml` for
advisories that scanners report but that do not affect sparrowed or are fixed
by our patches.

## Scope

In scope: the `sparrowed` CLI, `sparrowed-daemon`, the menu-bar app, the
installer, the guest image and the update channel at
`https://downloads.sparrowed.com`. Vulnerabilities in upstream components
(Docker Engine, containerd, runc, the Linux kernel, Alpine packages) are
welcome too; we will coordinate with upstream and ship the fix.
