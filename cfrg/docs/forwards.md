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

`NAMES_DIR` holds three tables, and one optional table (tab-separated, a header
row; `#` lines and blank lines are skipped):

| File | Columns read |
|---|---|
| `families.tsv` | `key`, `organisation`, `word` (may be empty) |
| `pieces.tsv` | `key` (the family), `repository`, `word` (may be empty) |
| `forge.tsv` | `org`, `name`, and optionally `archived` (`yes` or `no`, lowercase; without the column every repository is not archived, and any other value refuses the set) |
| `moved.tsv` (optional; absent like empty) | `former`, `org`, `repository`, `path`, `date` |

`moved.tsv` records a tool that moved into a letter repository as a folder (its
own repository archived): every forward of the former name — a `forge.tsv`
repository name, or a piece word that named it — keeps its name but leads to
the new home. For `git` that is `<forge>/{org}/{repository}/src/branch/main/{path}`
(letter repositories' default branch is `main`); for issues, prs, milestones,
wiki, releases, packages and knowledge the same page of the new repository,
since those pages have no folder. The flat and readable wiki, releases,
packages and knowledge names of a moved tool lead to the new repository through
their map values (the `git` folder rule stays per repository-level name), and
knowledge only follows the tool for the `repository` target: `yard` names the
family's yard, not the tool. The family level is unchanged (a family is not a
tool). A home that is itself a moved tool is followed to the end of the chain:
the folders are joined by `/` (a tool that moved into `H` as `p`, where `H` itself
moved into `K` as `q`, leads to `K` at `q/p`), and only the end of the chain is
checked against the gates below — an archived intermediate is expected, because a
moved tool's own repository is archived. A loop in the moves refuses the set with
one line naming the chain in order (`moved.tsv: a -> acme/h -> acme/a: the moves
form a loop`). `names.json` `moved` lists each row as written (its own home and
date); the forwards lead to the end of the chain.
`moved.tsv` is refused when its `date` is no `YYYY-MM-DD` date (the
column is required and carried in `names.json`), when one target is given two
different homes or one `former` names more than one tool, or when the end of the
chain is archived in `forge.tsv` or is the moved tool itself. `names.json` lists the
moved names under `moved` only when the table has rows, so the output stays
byte-identical without one.

The former repository can be deleted. A `former` that is no longer in `forge.tsv`
(and is no piece word with a name) stays a name: it is named as a repository of the
organisation in its row, so a snapshot without the deleted repository renders the
same forwards when the tool stayed in its organisation. When it moved to another
organisation, its names below the family forms of the old one end with the
repository, and those of the new one begin. When the new organisation has no family
here the tool gets no name and is listed under `left_out`. A misspelt `former` can
therefore not be told from a deleted repository: it becomes one more name.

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
that is no host label, a certificate that would need more than 100 names, a
`forge.tsv` row whose `archived` value (when the column exists) is neither `yes`
nor `no`, or a
`moved.tsv` row whose chain end `org`/`repository` is no row of `forge.tsv`, is archived
there or is the moved tool itself, whose `former` is on the forge but gets no name
here (a skipped organisation or one without a family),
names more than one tool or is listed twice, whose repository is given a second,
different home, whose `path` is empty, or whose `date` is no `YYYY-MM-DD` date
(the message names the row), or moves forming a loop (one line naming the chain
in order).

Left out and listed in `names.json`, never refused: a piece whose repository is
not on the forge yet (it is no name until it exists) and a repository whose name
is no host label, and a moved tool whose repository is gone and whose new
organisation has no family here.
