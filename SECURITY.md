# Security policy

The supported release series is **0.1.x**.

## Reporting a vulnerability

**[Report a vulnerability privately on GitHub](https://github.com/soyangelromero/the-box/security/advisories/new)**.
Please keep security problems out of public issues.

Include the affected version and steps to reproduce the problem. Before attaching logs or screenshots,
remove tokens, cookies, email addresses, gamertags and console identifiers.

You will receive an acknowledgement as soon as possible. Please allow time for a fix before disclosing the issue publicly.

## Sensitive data

The Box stores your Microsoft and Xbox session in a dedicated WebView2 profile.

```
%LOCALAPPDATA%\the-box\webview2
```

That directory contains authentication cookies. Never attach it to an issue, commit it, or share it.

## Scope

### Covered by this project

- The Rust host (`src/`)
- The injected scripts (`assets/js/`)
- The IPC boundary and URL allow-lists
- The WebView2 network interception and header injection logic.

### Outside this project

- Vulnerabilities in Microsoft's portals or Xbox services
- Issues caused by modifying the local WebView2 profile or configuration outside the application
- Better xCloud itself (report those to [redphx/better-xcloud](https://github.com/redphx/better-xcloud)).
