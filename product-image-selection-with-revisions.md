Quick reminder: What [Lars wants](https://stackable-workspace.slack.com/archives/C02FZ581UCD/p1796303793128779):

> 1. Versioning and delivery
> - What uniquely identifies an image: product, product version, a revision that goes up with every published build, from a patch or from a scheduled rebuild (base image updates), and the SDP version. That’s the “version” (if you need to use a new term to avoid ambiguity/thinking about other meanings of “version” that’s fine. We can call it Mrglbrpmft or whatever).
> - Tags (git and Docker) are pointers to it. They don’t have to be human readable, as long as there’s a mapping. But they should sort correctly (newer is visibly newer) if at all possible, and Docker tags are constrained: no +, so no semver build metadata. These docker tages are NOT used to determine the latest image however I’d say.
> - How this works with Exact / LatestPatch, and especially with SDP upgrades. Example: 26.11 Airflow 1.2.3 patch 5 → 27.3 Airflow 1.2.3 patch 0. The operator must never build a tag for a patch that doesn’t exist in the new line.
> - Do we also need to change the logic behind Exact?
> - How customers find out.
> - Output: a decision and/or an ADR (I know, old friend!)

### How users could already do it today (custom image)

```yaml
spec:
  image:
    productVersion: 1.2.3
    custom: oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11.0-r00042
```

Cons:

- This (potentially) brakes on SDP upgrade to 27.3.0, as the 27.3.0 operator pulls a 26.11.0 image
- By using `r00001` over `r1` we keep the revision list (alphabetically and semver sortable)

### Proposal

We ship 3 things: 1 immutable image (per revision) and 2 floating tags:

| Kind                           | Tag                                                                                       | Used by `upgradePolicy` |
| ------------------------------ | ----------------------------------------------------------------------------------------- | ----------------------- |
| Immutable image (per revision) | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11.0-r00001`, `-r00002`, `-r00003`, ... | `Exact`                 |
| SDP release floating tag       | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11.0`                                   | `LatestRevision`        |
| SDP release line floating tag  | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11`                                     | `LatestSDPPatch`        |

=> Users can pick what stability level vs. freshness they want. See the following CRD:

```yaml
spec:
  image:
    productVersion: 1.2.3
    upgradePolicy: Exact/LatestRevision/LatestSDPPatch
    exactRevisionSelector: # Only has an effect for "Exact"
      26.11.0: 42
```

The important part is to key the revision selector by the concrete release.

Pros:

- SDP upgrades "just works" (tm)

### Concrete examples

#### Default setup (exact)

```yaml
spec:
  image:
    productVersion: 1.2.3
    # Uses default of upgradePolicy: Exact
```

| Operator version | Image                                                          |
| ---------------- | -------------------------------------------------------------- |
| 26.11.0          | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11.0-r00001` |
| 26.11.1          | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11.1-r00001` |
| 27.3.0           | `oci.stackable.tech/sdp/airflow:1.2.3-stackable27.3.0-r00001`  |

#### Exact, but pull in a special revision

Let's assume `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11.0-r00002` fixes a critical CVE the customer cares about.
He expresses "for 26.11.0 I want to use the special revision 2".

```yaml
spec:
  image:
    productVersion: 1.2.3
    exactRevisionSelector:
      26.11.0: 2
```

| Operator version | Image                                                          |
| ---------------- | -------------------------------------------------------------- |
| 26.11.0          | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11.0-r00002` |
| 26.11.1          | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11.1-r00001` |
| 27.3.0           | `oci.stackable.tech/sdp/airflow:1.2.3-stackable27.3.0-r00001`  |

#### Automatically pull in new revisions

```yaml
spec:
  image:
    productVersion: 1.2.3
    upgradePolicy: LatestRevision
```

| Operator version | Image                                                   |
| ---------------- | ------------------------------------------------------- |
| 26.11.0          | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11.0` |
| 26.11.1          | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11.1` |
| 27.3.0           | `oci.stackable.tech/sdp/airflow:1.2.3-stackable27.3.0`  |

#### Automatically pull in new SDP versions

```yaml
spec:
  image:
    productVersion: 1.2.3
    upgradePolicy: LatestSDPPatch
```

| Operator version | Image                                                 |
| ---------------- | ----------------------------------------------------- |
| 26.11.0          | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11` |
| 26.11.1          | `oci.stackable.tech/sdp/airflow:1.2.3-stackable26.11` |
| 27.3.0           | `oci.stackable.tech/sdp/airflow:1.2.3-stackable27.3`  |

### How to make this a non-breaking feature

1. Rename field `stackableVersionPolicy` to `upgradePolicy` (using CRD versioning). We might to skip this as it's not important enough to cause a breaking change across the platform.
2. `LatestPatch` aliases to `LatestSDPPatch`
3. Going forward, `Exact` setups will default to the `-r00001` image (hardcoding is fine here). This is because if they would still use -stackable26.11.0 they would instead use a floating tag (and thus `LatestRevision`)
