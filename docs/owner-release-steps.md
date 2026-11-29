# Owner Release Steps

One-page checklist for the project owner. Every step here is an owner action
(registry accounts, PyPI, GitHub); agent phases stop at preparing artifacts.

## 1. Version sync (do this every release)

Registry versions are immutable per publish, and PyPI must match the official
registry. Bump all three together in one commit:

- `pyproject.toml` `version`
- `server.json` top-level `version`
- `server.json` `packages[0].version`

Add a `CHANGELOG.md` entry for the version, then commit.

## 2. Tag and push

```bash
git tag v0.X.0
git push origin main --tags
```

The `v*` tag triggers `.github/workflows/release.yml` (test, build, publish).

## 3. PyPI (Trusted Publisher)

The `publish-pypi` job uses PyPI Trusted Publishing. One-time linking on
PyPI for the `largefile` project:

- Owner: `peteretelej`, Repository: `largefile`
- Workflow filename: `release.yml`
- Environment name: `pypi`

If PyPI asks for it during the first publish, follow its Trusted Publisher
prompt instead of uploading a token-authed build.

## 4. Official MCP registry

Requires the `mcp-publisher` CLI (<https://github.com/modelcontextprotocol/registry>);
install it fresh per release rather than committing it to the project.

```bash
mcp-publisher login github   # browser auth as the repo owner
mcp-publisher validate       # must pass before publish
mcp-publisher publish        # publishes server.json
```

`mcp-publisher validate` must pass before every publish; fix any reported
schema issue in `server.json` first. Published versions are immutable: a bad
version number can only be superseded by publishing the next version.

## 5. Directory submissions

Ready-to-paste copy lives in `docs/3rd-party/listings.md`:

- PulseMCP: <https://pulsemcp.com/add-server>
- Glama: <https://glama.ai/mcp/servers> (indexes from the GitHub source)
- Smithery: <https://smithery.ai/docs>

Verify each listing renders the install snippet and description after
submission.

## 6. Post-merge verification (Trusted Publishing)

The `publish-pypi` job publishes via PyPI Trusted Publishing (OIDC), not a
token. After the release run finishes:

1. Open the workflow run for the tag and confirm the `publish-pypi` job used
   OIDC (`uv publish` step shows a trusted-publishing exchange, no token).
2. Check <https://pypi.org/project/largefile/> shows the new version with the
   expected files, and that the "Trusted Publisher" provenance is recorded on
   the release files.
3. If PyPI rejected the OIDC claim (`Forbidden` from the publish step), the
   Trusted Publisher mapping does not match: verify owner (`peteretelej`),
   repository (`largefile`), workflow filename (`release.yml`), and
   environment (`pypi`) on <https://pypi.org/manage/project/largefile/settings/publishing/>,
   delete the failed tag version attempt if any partial state exists, and
   re-tag.

## 7. Retire the legacy API token

Publishing no longer uses `PYPI_API_TOKEN`. Once the OIDC publish has
succeeded for this release:

1. Go to <https://pypi.org/manage/account/> and remove the
   `PYPI_API_TOKEN` API token, and delete the matching GitHub Actions secret
   (`Settings` > `Secrets and variables` > `Actions`).
2. If the token was stored anywhere locally (shell profiles, `.pypirc`,
   secret stores), remove those copies too.
3. Keep the Trusted Publisher mapping (step 3 above); it is the only
   remaining publish path.
