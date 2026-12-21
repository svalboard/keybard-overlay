# Signing

Two different signatures, for two different jobs.

| Signature | What it protects | Key | Status |
| --- | --- | --- | --- |
| **Update signature** (minisign, Tauri's updater) | An installed app only installs updates signed with this key, whatever server offered them | A key pair we generate; the public half is in `tauri.conf.json` | Throwaway key in use. A real one must be made before the first release. |
| **Authenticode** | Windows shows "Svalboard" as the publisher, and SmartScreen stops warning once the certificate has a reputation | A code-signing certificate, which must be bought | No certificate yet. The build is ready for one. |

## The update key

The public key in `tauri.conf.json` (`plugins.updater.pubkey`) is a **throwaway** made for testing. Its private half is outside this repository and must never ship in a release.

Before the first release:

1. Generate the real key, with a password, somewhere it will be kept:
   ```
   npx tauri signer generate -w keybard-overlay-updater.key
   ```
2. Put the new public key in `tauri.conf.json`.
3. Store the private key and its password as secrets for the release workflow (`TAURI_SIGNING_PRIVATE_KEY`, `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`), and keep an offline copy.

**Losing this key means installed apps can never be updated again**: they would have to be reinstalled by hand. Changing it has the same effect for everyone already installed.

## Authenticode

`scripts/sign.ps1` signs the program, the installers and the installer's plugins; Tauri's bundler calls it for each (`bundle.windows.signCommand`). With no certificate configured it leaves the files unsigned and says so, which is how development builds work. It reads one of these from the environment:

| Certificate | Variables |
| --- | --- |
| Azure Trusted Signing | `KEYBARD_OVERLAY_SIGN_AZURE_METADATA`, `KEYBARD_OVERLAY_SIGN_AZURE_DLIB`, plus the Azure sign-in variables |
| A certificate file | `KEYBARD_OVERLAY_SIGN_PFX`, `KEYBARD_OVERLAY_SIGN_PFX_PASSWORD` |
| A certificate in the Windows store or on a hardware token | `KEYBARD_OVERLAY_SIGN_THUMBPRINT` |

Checked here with a self-signed throwaway certificate: the program and the NSIS installer both come out signed (`signtool verify` finds the signature; it does not chain to a trusted root, as expected for a self-signed one).

### What to buy

Certificate authorities no longer hand out a certificate file: since 2023 the private key must live on a hardware token or in a cloud signing service. That leaves two workable choices.

| Option | Cost | Works in GitHub Actions | Notes |
| --- | --- | --- | --- |
| **Azure Trusted Signing** (recommended) | About $10 a month | Yes, no hardware | Microsoft checks the business's identity once. Offered to organizations in the US, Canada, the EU and the UK, and to individual developers in the US and Canada. Certificates are short-lived and renewed for us, and SmartScreen reputation attaches to the verified identity. |
| An OV or EV certificate from a certificate authority, with cloud signing (DigiCert KeyLocker, SSL.com eSigner) | Roughly $300 to $700 a year | Yes, through the vendor's tool | EV no longer skips SmartScreen's warm-up period, so there is little reason to pay for it. |
| The same on a USB token | Roughly $250 to $500 a year | No: the token must be plugged into the machine that signs | Only sensible if releases are signed by hand on one PC. |

These prices and eligibility rules are from the vendors' public pages and have not been checked by buying anything.

Whichever is chosen, expect SmartScreen to keep warning for the first downloads of the first signed release, until the publisher has a reputation.

### Not signed today

The Python app's Windows ZIP is not signed and can't usefully be: it downloads Python and Qt on first launch. This app is one program and one installer, so one signature covers everything a user runs.

## macOS, for later

A Developer ID certificate (Apple Developer Program, $99 a year), the hardened runtime, notarization with `notarytool` and stapling. Tauri's bundler does all of it from environment variables. Nothing is set up, and it needs a Mac to build on.
