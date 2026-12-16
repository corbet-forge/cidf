# Forwards

`cfrg forwards render` turns a names set (families, their lettered pieces and
the forge's repository list) into short host names that forward to the forge's
pages, for an Angie or nginx edge. Every name answers only after single sign-on,
then with a redirect:

| Level | Name | Forwards to |
|---|---|---|
| service | `issues.<domain>` | `<forge>/issues` |
| family | `<family>.issues.<domain>` | `<forge>/org/<organisation>/issues` |
| repository | `<repository>.<family>.issues.<domain>` | `<forge>/<organisation>/<repository>/issues` |

A family is named by its key and by its word; a repository by its name and, when
it is a lettered piece, by the piece's word. The path of the request is kept
(`<repository>.<family>.issues.<domain>/12` goes to `.../issues/12`). The
services are `git` (repository and organisation pages; no service level),
`issues`, `prs` and `milestones`, each switched per domain.

```sh
cfrg forwards render --names NAMES_DIR --config forwards.json --out OUT_DIR
```

## Input

`NAMES_DIR` holds three tables (tab-separated, a header row; `#` lines and blank
lines are skipped):

| File | Columns read |
|---|---|
| `families.tsv` | `key`, `organisation`, `word` (may be empty) |
| `pieces.tsv` | `key` (the family), `repository`, `word` (may be empty) |
| `forge.tsv` | `org`, `name` |

The configuration (example: `cfrg-cli/tests/it/fixtures/forwards/forwards.json`):

| Field | Meaning |
|---|---|
| `forge` | the forge's base URL |
| `services.<service>.<domain>` | the switch of one service on one domain |
| `families` | `"all"`, or a list of family keys |
| `signon.upstream`, `signon.resolver` | the sign-on helper (an oauth2-proxy answering `/oauth2/auth`) and the DNS server that resolves it |
| `issuers.<domain>` | optional: the cert-manager ClusterIssuer of that domain's certificates. Without it `corbet.ch` uses `letsencrypt-dns01` and `corbet.internal` gets no certificates |
| `services.wiki.<domain>` | optional: the wiki forward. `<repository>.wiki.<domain>` and `<letter word>.<family word>.wiki.<domain>` lead to the repository's wiki; no family level, no keys, and `wiki.<domain>` itself answers nothing. A repository name that two organisations hold gets no name (`names.json` `wiki_duplicates`); `names.json` `wiki_names` lists every name below `wiki.<domain>` |
| `skip_organisations` | optional: organisations that get no name in any service (an archive kept whole but fed into nothing); `names.json` `skipped` counts them and their repositories |

## Output

| File | Content |
|---|---|
| `forwards.conf` | an http-level include: the maps and the servers. Before sign-in a known and an unknown name answer the same (a redirect to sign-in); after it an unknown name is 404. The includer sets the map hash sizes (`map_hash_max_size`, `map_hash_bucket_size`) for the number of names, BEFORE its first `map`: Angie and nginx fix them at the first map of the http block, so the include cannot |
| `certificates.yaml` | cert-manager Certificates, one per service and domain that has an issuer: the service, `*.<service>` and `*.<family form>.<service>` |
| `names.json` | what was enabled, the number of families and names, and what was left out and why |

## The gate

The whole set is refused (exit 1, nothing written, one line per problem on
standard error) when a name would lead to two places: a piece's word that is the
name of another repository of the same organisation, a family form that names
two organisations, a family whose organisation has no repository, a family form
that is no host label, or a certificate that would need more than 100 names.

Left out and listed in `names.json`, never refused: a piece whose repository is
not on the forge yet (it is no name until it exists) and a repository whose name
is no host label.
