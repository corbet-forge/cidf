# cidf

One model of a git forge for a program run by a person with their own credential: the kind of forge told from its
address, the web links into it, a person's sign-in with quiet renewal, and the operations a program asks of a forge,
behind one trait for every kind of forge.

| Operation | Forgejo / Gitea | GitHub | GitLab | Bitbucket |
|---|---|---|---|---|
| Kind from the address (a setting overrides it), web links, git remotes | yes | yes | yes | yes |
| Sign-in (PKCE to a loopback address), quiet renewal, the system's keyring | yes | not yet | not yet | not yet |
| Who am I; my repositories; a file at a revision; pull requests and commit statuses, read; a release file | yes | yes | not yet | not yet |
| Open a pull request; set a commit status | yes | not yet | not yet | not yet |

"Not yet" is an answer, not a guess: the operation returns `Error::NotSupported`.

```rust,no_run
use std::sync::Arc;

let http = Arc::new(cidf::http::Client::default());
let forge = cidf::detect(http.as_ref(), "https://codeberg.org", None)?;
let api = cidf::connect(forge.clone(), http, Some(cidf::Token::new("...")));
let me = api.whoami()?;
println!("{} at {}", me.login, forge.base);
# Ok::<(), cidf::Error>(())
```

The application a program signs in through is the program's setting (its client id at each forge): this crate knows
none. The synchronous client (`cidf::http::Client`) uses rustls with the system's certificate verifier; a program with
its own HTTP stack implements `cidf::http::Http`.

## Licence

LGPL-3.0-only WITH LGPL-3.0-linking-exception (see `LICENSE` and `LICENSES/`).
