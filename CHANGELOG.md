# Changelog

## 0.1.0 (unreleased)

- The forge model for a person's program: `detect`, `Forge` with web links, `parse_remote`, the `Api` trait with the
  Forgejo/Gitea driver (every operation) and the GitHub driver (the read side), `SignIn` (PKCE, loopback) with `renew`,
  `CredentialStore` (keychain, secret service, private file) and `Session` (quiet renewal).
