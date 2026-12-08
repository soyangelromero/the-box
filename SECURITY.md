# Security policy

## Supported versions

| Version | Supported |
| --- | --- |
| 0.1.x | Yes |

## Reporting a vulnerability

Please **do not open a public issue** for security problems. Use GitHub's private vulnerability reporting:

1. Open the repository's **Security** tab.
2. Select **Report a vulnerability**.
3. Include the affected version, steps to reproduce and any relevant logs or screenshots with tokens removed.

You will receive an acknowledgement as soon as possible. Please allow time for a fix before disclosing the issue publicly.

## Sensitive data

XCloud-RS stores the Microsoft/Xbox session in a dedicated WebView2 profile:

```
%LOCALAPPDATA%\xcloud-rs\webview2
```

That directory contains authentication cookies. Never attach it to an issue, commit it, or share it. The repository itself does not contain tokens, cookies, account identifiers or personal data.

## Scope

In scope:

- the Rust host (`src/`);
- the injected scripts (`assets/js/`);
- the IPC boundary and URL allow-lists;
- the WebView2 network interception and header injection logic.

Out of scope:

- vulnerabilities in Microsoft's portals or Xbox services;
- issues caused by modifying the local WebView2 profile or configuration outside the application;
- Better xCloud itself (report those to [redphx/better-xcloud](https://github.com/redphx/better-xcloud)).
