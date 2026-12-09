# Deploy from GitHub Actions

Use this guide for the Linux host that runs the league bot. For a local instance,
follow [Run the bot](../rust/README.md#run-the-bot).

## Prepare the host

Install Git, Docker with Compose, and Tailscale. The [deploy workflow](../.github/workflows/deploy.yml)
connects over SSH as `cama`. Docker group membership gives that account
root-level access to the host.

On a new server, create the account and checkout.

```sh
sudo useradd -m -s /bin/bash cama
sudo usermod -aG docker cama
sudo -iu cama git clone https://github.com/cama-apps/cama-mm.git /home/cama/cama-mm
sudo -iu cama mkdir -p /home/cama/cama-mm/data
```

Make sure `cama` can fetch `origin/main` unattended. Deployment forces the
checkout to the released commit and discards local edits to tracked files.

- Follow [Discord setup](../README.md#add-cama-to-a-server). Store the token
  and [settings](../rust/README.md#configuration) in `~/cama-mm/.env` as
  `cama`. Set the file mode to `600`.
- Both `cama` and container UID/GID `1001:1001` need write access to `data/`,
  including database files and backups. If the IDs differ, grant both access
  to existing files and set default permissions for new files.
- Authorize a dedicated deploy public key in `~cama/.ssh/authorized_keys`.
  Use mode `700` for the directory and `600` for the file. Keep the private
  key off the server.

## Connect Actions

Allow Tailscale clients tagged `tag:ci` to reach SSH on the host. Set these
repository secrets under **Settings → Secrets and variables → Actions**.

| Secret | Value |
| --- | --- |
| `SSH_HOST` | Server address reachable through Tailscale |
| `SSH_KEY` | Private key matching the authorized deploy key |
| `TS_OAUTH_CLIENT_ID`, `TS_OAUTH_SECRET` | Tailscale OAuth credentials allowed to use `tag:ci` |

The workflow uses its GitHub token to pull the release image.

## First start

[Deployment](../scripts/deploy-runtime) requires a nonempty
`data/cama_shuffle.db`. Choose the appropriate starting point.

- **Existing league** — Stop the old writer and restore a consistent SQLite
  backup at that path. Keep the original backup. Check file permissions.
- **New league** — As `cama`, follow the [Compose startup steps](../rust/README.md#run-the-bot)
  in `~/cama-mm` once to initialize the database. Skip directory creation
  if you already set permissions above. Keep the same Compose project (`cama-mm`) for deployment.

## Verify a release

After a successful Release on `main`, check the Deploy run. It pulls the image
for that commit, backs up SQLite, tests migrations on a copy, and checks the
running revision and health. On failure, inspect the workflow log for the
failed step and whether the previous version was restored.

As `cama`, inspect the service from the checkout.

```sh
cd ~/cama-mm
./scripts/runtime-compose ps
./scripts/runtime-compose logs --tail 100 bot
```
