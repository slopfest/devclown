# devclown

devclown is a tool to provision cloud dev boxes. This initial version targets
IBM Cloud VPC (via its REST API) and delivers an x86-64 virtual server running
Fedora Cloud, reachable over SSH on a floating IP, with a persistent home and
fast scratch space set up for development and packaging work.

## Usage

```
devclown config           set up the API key and other settings
devclown new [NAME]       create a box
devclown list             list everyone's boxes and their addresses
devclown ssh [NAME]       log in to a box, or run a command on it
devclown stop [NAME]      stop a box; it keeps its disks and address
devclown start [NAME]     start it again
devclown destroy [NAME]   delete a box, keeping its data volume
```

This tool is meant for a single user or a small team. An account is shared and
boxes (and other resources) are named after their user. The user name is picked
up from the environment (`$USER`), and can be overridden with `--user` or set
with `devclown config`. There is no real isolation between users beyond the
naming convention. This tool is neither designed nor suitable for untrusted
environments.

`devclown new` options:

| Option | Default | |
|---|---|---|
| `--release N` | current stable | Fedora Cloud release |
| `--profile NAME` | `hx4da-16x64` | instance profile |
| `--boot-size GB` | 100 | boot volume |
| `--data-size GB` | 500 | data volume (`/home/USER`) |
| `--ssh-key PATH` | `~/.ssh/id_ed25519.pub`, else `id_rsa.pub` | key to install |
| `--allow-ssh-from ADDR\|CIDR` | `0.0.0.0/0` | who may reach SSH; repeatable |
| `--dry-run` | | only report what exists and what would be created |

`new` can be repeated: it finds what is already there by name and carries on,
which is also how to finish a run that was interrupted. When it returns the box
answers SSH (`ssh USER@ADDRESS`), but first boot is still upgrading and
installing packages, and reboots once when done.

## Authentication

devclown uses the API key in `IBMCLOUD_API_KEY`, else the one saved by
`devclown config`, else the session of the `ibmcloud` CLI (`ibmcloud login`),
whose token it borrows. No CLI plugins are needed.

`devclown config` asks for the API key and the user name, and writes them to
`~/.config/devclown/config.toml` as `ibm_cloud_api_key` and `user`. The key is
stored as it is, in a file only you can read. Both are fallbacks:
`IBMCLOUD_API_KEY` and `--user` come first when given.

The account owner can create API keys from https://cloud.ibm.com/iam/apikeys or
via the CLI with `ibmcloud iam api-key-create`.

## Access

An API key can do whatever its owner can, and devclown needs far less than an
account administrator has. `scripts/setup-iam` sets up just that much, for an
administrator to hand out. It needs the `ibmcloud` CLI, logged in, and `jq`,
and creates:

- the resource group `devclown`, which devclown then puts everything in
- two custom roles with only the actions devclown calls: `Devclown` for VPC
  and `DevclownStorage` for object storage (the lists are in the script)
- the IAM authorization that lets the image service read from the object
  storage in that resource group
- the access group `devclown`, which has those roles in that resource group
  and nothing anywhere else

On a new account, an administrator runs `scripts/setup-iam` and then
`devclown new` once: the VPC and the object storage instance are created by
whoever gets there first, and that takes more than the access group allows.
After that its members can do everything else, a subnet for another zone and
the import of a new Fedora release included. To add someone:

```
ibmcloud iam access-group-user-add devclown USER@EXAMPLE.COM
```

`scripts/setup-iam` can be run again at any time; it brings the roles up to
date and replaces the access group's policies with its own.

## What gets created

Everything lives in `us-south`, in the resource group named `devclown` if
there is one (`scripts/setup-iam` creates it), else the account's default
group (one named `devclown` is created if the account has none).

Every name starts with `devclown`, and what belongs to one person has their
user name next, so the account shows what came from where.

Shared by everyone:

- VPC `devclown` and a subnet `devclown-<zone>`. What IBM Cloud creates along
  with a VPC is renamed from its random name: `devclown-default-acl`,
  `devclown-default-sg`, `devclown-default-routes`, and an address prefix
  `devclown-<zone>` per zone
- a Fedora Cloud image. Fedora Cloud is not in IBM's catalog, so the Generic
  qcow2 is downloaded (cached in `~/.cache/devclown`), uploaded to a bucket in
  an object storage instance named `devclown`, and imported as a custom image
  with the generic operating system type; an IAM authorization lets the image
  service read from that instance. An image already imported from the same
  file is reused.

Per user:

- the SSH key, `devclown-USER-<fingerprint>`, unless the same key is already
  registered under another name

Per box `NAME` (in full, `devclown-USER` or `devclown-USER-...`):

- the instance, in the first zone that offers the profile
- boot volume `NAME-boot`, deleted with the instance
- data volume `NAME-data` (`10iops-tier`), **kept** when the instance is deleted
- security group `NAME`: SSH from `--allow-ssh-from`, ICMP, and all outbound
- floating IP `NAME`, on a network interface and private address also named
  `NAME`
- the instance storage disk shows up as `NAME-scratch`

`destroy` removes the per-box resources except the data volume; a later
`devclown new NAME` attaches that volume again, home directory intact. Pass
`--delete-data` to remove it too. The shared resources are never deleted.
Volumes, floating IPs and images are billed for as long as they exist, also
while a box is stopped.

## The box

cloud-init (see `guest/`) does the following on first boot:

- formats the data volume as btrfs and mounts it on `/home/USER`
- formats the instance storage as btrfs, with subvolumes mounted on
  `/var/cache`, `/home/USER/.cache` and `/var/lib/mock`
- with instance storage, links `/home/USER/.cache/mkosi` to
  `/home/USER/.mkosi-cache` on the data volume, so that mkosi's cache is kept
  on the same mount as the home and what it builds moves into place with a
  rename instead of a copy
- pins dnf to one Fedora mirror (`/etc/dnf/repos.override.d/`), as the ones
  MirrorManager picks for IBM Cloud are poor
- upgrades all packages, installs `fedora-packager`, `centos-packager`,
  `mock-centos-sig-configs`, `screen` and `claude-code` (from Anthropic's
  repository), makes vim the default editor, and adds the user to the `mock`
  group
- pins mock's Fedora, EPEL and CentOS Stream chroots, Hyperscale's included,
  to fixed mirrors too, by replacing the metalinks in `/etc/mock/templates/`
  with base URLs (the edited templates no longer follow updates of the
  packages they come from)
- installs `ccache`, which Fedora puts in front of the compilers in login
  shells, and turns on mock's ccache plugin for the Fedora and EPEL chroots,
  Hyperscale's included (CentOS Stream on its own has no ccache to install).
  Both caches are on the instance storage, `/home/USER/.cache/ccache` and
  `/var/cache/mock/CHROOT/ccache`, and may grow to 25G, mock's for each
  chroot
- reboots

All of these filesystems are mounted with `compress=zstd:1`.

IBM Cloud discards instance storage whenever an instance is stopped. A unit
(`devclown-storage.service`) recreates the scratch filesystem early at boot when
that has happened, so after `devclown stop` and `start` the caches are empty
but everything is mounted as before.

If first boot fails, the box is left up without rebooting; the log is
`/var/log/cloud-init-output.log`.

## License

MIT; see [LICENSE](LICENSE).
