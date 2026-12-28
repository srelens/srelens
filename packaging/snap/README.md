# Snap package (`srelens`)

```sh
sudo snap install srelens --classic
```

Not in the store yet: see [Setting it up](#setting-it-up).

| File | What it is |
| --- | --- |
| `snap.yaml` | The snap's metadata, as a template. Version `0.0.0`. |
| `launch.sh` | What the snap runs to start srelens. |
| `build.sh` | Packs a release's AppImage with the two files above. |
| `test.sh` | Tests for them over a stand-in AppImage. |
| `smoke.sh` | Installs a built snap and checks that its window shows srelens. Meant for a throwaway machine. |
| `shows-ui.sh` | Reads the text of a screenshot for `smoke.sh`. |

## Design notes

- **Classic, not strict.** A kubeconfig names the program that signs you in
  (`aws`, `gcloud`, `kubelogin`, any krew plugin), and srelens runs it from
  wherever you installed it, with your own `~/.aws` or `~/.config/gcloud`. It
  runs your `kubectl`, `helm` and shell the same way. A strict snap can start
  none of them, and cannot read `~/.kube` without a separate approval.
- **Built from the AppImage, not the `.deb`.** A classic snap sees the host's
  `/usr`, not its own, and WebKitGTK has the path of its helper processes
  compiled in. The AppImage is the one release artifact whose WebKitGTK is
  already changed to look beside itself, so it needs nothing from the host's.
  What the AppImage does need from the host, the snap needs too: glibc 2.35 and
  the Wayland client libraries.
- **`launch.sh` replaces the AppImage's `AppRun`.** `AppRun` exports
  `LD_LIBRARY_PATH` and `PYTHONPATH`, which every tool srelens starts would
  inherit. srelens finds its libraries without them. WebKitGTK's helpers and
  GTK's modules did not, so `build.sh` corrects the library path inside them.
- **`snap pack`, not `snapcraft`.** There is nothing to compile, so the metadata
  is written by hand. `snapcraft` is only used to upload.
- **amd64 only**, as the desktop release is.

## Updates

snapd refreshes the snap by itself. srelens knows when it runs from the snap:
Settings → Updates points at `sudo snap refresh srelens` instead of offering an
install, and the `srelens` command it links for MCP clients is
`/snap/bin/srelens`, which outlives a refresh.

## How it's published

`.github/workflows/snap-publish.yml` runs after a **stable** release is
published. It downloads the release's AppImage, checks it against the sha256
digest GitHub records for it, packs it, installs the result, starts it, and
uploads it to the `stable` channel. A snap whose window does not show srelens is not
uploaded.

It can also be run by hand for any published stable version, and on a pull
request that changes the packaging it does everything except the upload.

## Setting it up

These need the publisher's own account:

1. Create an [Ubuntu One](https://login.ubuntu.com) account, accept the
   developer terms, and register the name at
   <https://snapcraft.io/register-snap>.
2. Create a token limited to this snap and channel, and save the contents of
   `snap-token.txt` as the repository secret `SNAPCRAFT_STORE_CREDENTIALS`.
   Delete the file afterwards.

   ```sh
   snapcraft export-login --snaps=srelens --channels=stable \
     --expires=2027-12-28T00:00:00Z snap-token.txt
   ```

3. Run **Actions → Publish Snap** once. The store holds a classic snap for
   review.
4. Ask for classic confinement in the
   [store-requests](https://forum.snapcraft.io/c/store-requests/19) category of
   the Snapcraft forum. The matching entry in the
   [supported categories](https://snapcraft.io/docs/reference/administration/reviewing-classic-confinement-snaps/)
   is "kubernetes tools requiring arbitrary authentication agents".

Until the secret exists the publish **skips** rather than failing, so releases
keep working. The token expires: an upload that fails to sign in needs a new one.

## Building one by hand

```sh
sh packaging/snap/build.sh 1.2.3 srelens_1.2.3_amd64.AppImage out
sudo snap install --dangerous --classic out/srelens_1.2.3_amd64.snap
```
