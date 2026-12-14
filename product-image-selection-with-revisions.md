Quick reminder: What [Lars wants](https://stackable-workspace.slack.com/archives/C02FZ581UCD/p1796303793128779):

> 1. Versioning and delivery
> - What uniquely identifies an image: product, product version, a revision that goes up with every published build, from a patch or from a scheduled rebuild (base image updates), and the SDP version. That’s the “version” (if you need to use a new term to avoid ambiguity/thinking about other meanings of “version” that’s fine. We can call it Mrglbrpmft or whatever).
> - Tags (git and Docker) are pointers to it. They don’t have to be human readable, as long as there’s a mapping. But they should sort correctly (newer is visibly newer) if at all possible, and Docker tags are constrained: no +, so no semver build metadata. These docker tages are NOT used to determine the latest image however I’d say.
> - How this works with Exact / LatestPatch, and especially with SDP upgrades. Example: 26.11 Airflow 1.2.3 patch 5 → 27.3 Airflow 1.2.3 patch 0. The operator must never build a tag for a patch that doesn’t exist in the new line.
> - Do we also need to change the logic behind Exact?
> - How customers find out.
> - Output: a decision and/or an ADR (I know, old friend!)

### Proposal

We have 2 docker-images release branches (currently only one):

* `26.11-backports`: Bugfixes and security fixes
* `26.11-security-fixes`: Only security fixes

We ship multiple things:

| Kind                           | Tag                                                                                                    | Used by `upgradeChannel` |
| ------------------------------ | ------------------------------------------------------------------------------------------------------ | ----------------------- |
| Immutable backport image       | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11-backports-r00001`, `-r00002`, `-r00003`, ...      | `ExactBackport`         |
| Immutable security-fixes image | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11-security-fixes-r00001`, `-r00002`, `-r00003`, ... | `ExactSecurityFix`      |
| Backport floating tag          | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11-backports`                                        | `Backports`             |
| Security fixes floating tag    | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11-security-fixes`                                   | `SecurityFixes`         |

=> Users can pick what stability level vs. freshness they want
=> It's already hard enough to convince e.g. a bank to automatically systematically pull in updated images. I fear it#s even harder when they can contain bugfixes and stuff. So we also offer a "CVE only" fix channel.

See the following CRD:

```yaml
spec:
  image:
    productVersion: 1.2.3
    upgradeChannel: ExactBackport/ExactSecurityFix/Backports/SecurityFixes # defaults to "ExactBackport"
    exactRevisionSelector: # Only has an effect for "ExactBackport"
      "26.11": 42
```

The important part is to key the revision selector by the SDP release.

Pros:

- SDP upgrades "just works" (tm)

### Development process changes

Pretty similar to what we already do:

* For bugfixes: Backport into `26.11-backports`
* For security fixes: Backport into `26.11-backports` and `26.11-security-fixes`

=> backporting bot. We slap labels such as `backport/security-fix` or `backport/bugfix` on the PRs merged to main and a bot automatically tries to raise backport PRs for the last X SDP release lines.

When a commit to a `26.11-{backports/security-fixes}` branch is pushed, a new backports/security-fixes image is build and pushed as a new revision as well as floating tag. Clever people need to limit CI to only build the affected images - specific NiFI version, all NiFi versions, all Java images or all images.

=> If we have a CVE fix, there will *only* be a new `security-fixes` revision (no `backports` revision).

### Concrete examples

#### Default setup (ExactBackport)

```yaml
spec:
  image:
    productVersion: 1.2.3
```

| Operator version | Image                                                                  |
| ---------------- | ---------------------------------------------------------------------- |
| 26.11.0          | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11-backports-r00001` |
| 26.11.1          | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11-backports-r00001` |
| 27.3.0           | `oci.stackable.tech/sdp/airflow:1.2.3-stackable27.3-backports-r00001`  |

#### Exact, but pull in a special bugfix/CVE fix

Let's assume `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11-backports-r00002` fixes a critical bug or CVE the customer cares about.
He expresses "for 26.11 I want to use the special backport revision 2".

```yaml
spec:
  image:
    productVersion: 1.2.3
    exactRevisionSelector:
      "26.11": 2
```

| Operator version | Image                                                                  |
| ---------------- | ---------------------------------------------------------------------- |
| 26.11.0          | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11-backports-r00002` |
| 26.11.1          | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11-backports-r00002` |
| 27.3.0           | `oci.stackable.tech/sdp/airflow:1.2.3-stackable27.3-backports-r00001`  |

#### Exact, but pull in a special CVE fix

Let's assume `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11-security-fixes-r00042` fixes a critical CVE the customer cares about.
He expresses "for 26.11 I want to use the special backport revision 2".
He's also a bank and *only* wants CVE fixes, but no bug fixes.

```yaml
spec:
  image:
    productVersion: 1.2.3
    upgradeChannel: ExactSecurityFix
    exactRevisionSelector:
      "26.11": 2
```

| Operator version | Image                                                                       |
| ---------------- | --------------------------------------------------------------------------- |
| 26.11.0          | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11-security-fixes-r00002` |
| 26.11.1          | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11-security-fixes-r00002` |
| 27.3.0           | `oci.stackable.tech/sdp/airflow:1.2.3-stackable27.3-security-fixes-r00001`  |

#### Automatically pull in bug and CVE fixes

```yaml
spec:
  image:
    productVersion: 1.2.3
    upgradeChannel: Backports
```

| Operator version | Image                                                           |
| ---------------- | --------------------------------------------------------------- |
| 26.11.0          | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11-backports` |
| 26.11.1          | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11-backports` |
| 27.3.0           | `oci.stackable.tech/sdp/airflow:1.2.3-stackable27.3-backports`  |

#### Automatically pull in new SDP versions

```yaml
spec:
  image:
    productVersion: 1.2.3
    upgradeChannel: LatestSDPPatch
```

| Operator version | Image                                                                |
| ---------------- | -------------------------------------------------------------------- |
| 26.11.0          | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11-security-fixes` |
| 26.11.1          | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11-security-fixes` |
| 27.3.0           | `oci.stackable.tech/sdp/airflow:1.2.3-stackable27.3-security-fixes`  |

### How to make this a non-breaking feature

1. Rename field `stackableVersionPolicy` to `upgradeChannel` (using CRD versioning). We might to skip this as it's not important enough to cause a breaking change across the platform.
2. `LatestPatch` aliases to `Backports`
3. Going forward, `Exact` setups will default to the `-backports-r00001` image (hardcoding is fine here).
