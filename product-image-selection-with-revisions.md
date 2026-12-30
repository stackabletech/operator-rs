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

# Diff to Malte

* 26.11 instead of 26.11.0. If we can ship bugfixes as revisions, why even over a SDP patch level?
* channel naming
* no enhancements channel
* Keep docker-images branches changes minimal, improve later

# Diff to Sönke

* 26.11 vs 26.11.0 again
* Batch "unimportant" stuff into weekly shipments
* release branches are called differently. I like to give all streams an explicit name -> future proof

# Open questions

* Retention? How long to keep revisions? 00001 and latest obviously forever

* When going with 26.11.0 instead of 26.11: Do we only backport into the *last* 26.11.x release? This forces SDP users to upgrade to the latest SDP version before being able to pull in a CVE fix. => It's impossible to modify 26.11.0, 26.11.1 and 26.11.2 if the branch is only called "26.11-XXX"












# 1. Define “channel/stream/flavor” variants

  => We decided on "channel". These are:
  => 1. Only security fixes: `security`. Considered alternatives: `security-fix` (more accurate, but too lengthy)
  => 2. Security fixes and bugfixes: `fix` Considered alternatives: `bugfix` (missing the security part), `security-and-bugfix` (more accurate, but too lengthy), `backport` (includes too much)
  => 3. *Not for now (only planned, not implemented)*, we can add that later if requested by customers: `enhancement` Considered alternatives: `feature` (technically wrong, as it not only include features, but also fixes), `security-and-bugfix-and-feature` (more accurate, but too lengthy). However, we will not put features in 2 just because "we don't have a better place".

Final TODO, decide on this sentence:
We also considered naming the channels after "the diff to the underlying channel", e.g. "security/bugfix/feature". However, we can imagine future channels, that are not a simple linear list, but a more complex tree. We therefore went with a semantic meaning of "what's in this channel" and not "what does this channel offer on top of the underlying one"?
=> If we go with "diff" it will be security/bugfix/feature

Just for the record, how others are doing it:

RedHat: security/bugfix/enhancement
OpenShift: It's complicated
Ubuntu: security/update (They call their channels "pockets")

# 2. Define **product** image tag naming convention

If we can ship bugfixes as revisions, why even over a SDP patch level on the product images?

### Option 1 (not chosen): `airflow:1.2.3-stackable26.11.0-security-r0001` (better safe than sorry)

We don't see a reason to ever bump this higher than `.0`. However, if for *some* reason we can't keep this promise (we need to break the operator <-> image contract), we have the *option* of bumping it. This needs to be extensively discussed once it happens.

If the SDP releases 26.11.0, 26.11.1 and 26.11.2 are available, we we only ship a new revision to 26.11.2.
The reason is that we *absolutely* need to make this operator <-> image contract breakage - so it's impossible to solve in `26.11.{0,1}` -> We can only solve the problem in 26.11.2 -> It's the reason 26.11.2 exists in the first place.

TODO: Think of a concrete example.

One can argue it's bad for users, they first need to upgrade SDP (26.11.0 -> 26.11.2) to get a CVE fix (without resorting to custom images).
However, Option 2 would yeeeeet it out into their 26.11.0 setup, thus breaking it - is this really better? ;P
Side note: "Legally" we are allowed to have breaking changes to fix security issues.

### Option 2 (chosen): `airflow:1.2.3-stackable26.11-security-r0001` (optimistic)

* Every operator needs to be able to work with all older product images of the same SDP release line.
** E.g. we can't add a new binary to the product image to fix a bug.
** E.g. if we are missing a `/foo.jar` symlink to a `/foo-1.2.3.jar` file and need to update the JAR file to `/foo-1.2.4.jar`
*** This concrete example can be solved, as the operator going forward will use `/foo-*.jar`.
** Technically we are allowed to do breaking changes to fix security issues, so this is mostly a problem for the `fixes` channel.
** Note that this requires product images to be backward and forward compatible with all operator versions (operator needs to work with it's version and the latest version). Currently, an operator only needs to work with it's and the latest version.
** Question: **How high is the likelihood of a bugfix breaking the operator <-> image contract???**

### Outcome

We think it's worth accepting the new constraints (all images within a release lines need to be compatible) and going with Option 2, as this makes everything much easier and simpler.

# 3. CRD design → How to automatically pull them in

```yaml
spec:
  image:
    productVersion: 1.2.3
    # stackableVersionPolicy field is gone
    channel: # optional, defaults to {name: Security, revisionSelector: {exact: {}}}
      name: Security/Fix/Enhancement # Mandatory, so that users need to make an explicit choice one they want to tune something
      revisionSelector: # optional, defaults to {exact: {}}
        latest: {}
        exact: # optional, defaults to null. If release is not given, default to 0
          "26.11": 42
        # Alternative proposal by Malte:
        # exact: 0 # defaults to 0
        # This also renames "revisionSelector" to "revision"
        # sbernauer and soenkeliebau dislike this alternative, as it breaks on SDP upgrade. E.g. stating "revision: 42" and upgrading from SDP 26.11 -> 27.3 brakes the setup, as it tries to pull the revision 42, which doesn't exist yet.
```

### Considered alternative: Complex enum

```yaml
spec:
  image:
    productVersion: 1.2.3
    # stackableVersionPolicy field is gone
    channel: # optional complex enum
      security:
        revisionSelector: # optional, defaults to {exact: {}}
          latest: {}
          exact: # optional, defaults to null. If release is not given, default to 0
            "26.11": 42
      # XOR
      fix:
        revisionSelector: ... # Same as above
      # XOR
      enhancement:
        revisionSelector: ... # Same as above
      # XOR
      custom:
        # customerName is set via operator CLI arg???
        customerChannelName: team-a
        upstreamChannelName: security
        revisionSelector:
          latest: {}
          exact:
            "26.11":
              stackableRevision: 42 # mandatory
              customerPatch: 0 # optional, defaults to latest customerRevision for the given stackableRevision
```

### Outlook

Future work might be done for the product version as well. However, we will likely not use "channels" for that.
This is just an experiment, nothing to decide on!

```yaml
spec:
  image:
    productVersion:
      # OR (mutually exclusive)
      exact: 1.2.3
      patchLine: "1.2"
      majorLine: "1"
      lts: {}
      latest: {}

    channel: ...
```

# 4. How often to we want to ship a new revision?

All 3 channels: On commit, also weekly (Wednesday) if no release during the last 7 days. It can always be triggered manually, e.g. if a base image update is sufficient.

# 5. Customer images

## Image tags

To start, customers need to provide

1. Which channel they want to follow
2. A name for the "custom channel": E.g. `team-a` (preferred) or `trino-with-http-proxy`
3. A list of patches they want to be included
4. A list of what products (e.g. trino) they want to have builds, so we don't need to always build *everything*

Lars said we can easily get a a nickname (e.g. "super-customer") or random sequence "abcdef" for the customer (think of a UUID, which is ok-ish to accidentally leak)

Upstream SDP image `oci.stackable.tech/sdp           /airflow       :1.2.3-stackable26.11-security-r0042`
<!--Variant  :         `oci.stackable.tech/super-customer/airflow:1.2.3-stackable26.11-security-r0001` => Because of Harbour permissions we need to use a repo per customer -->
<!--Variant  :         `oci.stackable.tech/super-customer/airflow:1.2.3-stackable26.11-trino-with-http-proxy-r0042` => Can also be called "r0042" -->
<!--Variant  :         `oci.stackable.tech/super-customer/airflow:1.2.3-stackable26.11-trino-with-http-proxy-r0001` -->
<!--Variant  :         `oci.stackable.tech/super-customer/airflow:1.2.3-stackable26.11-team-a-r0001` -->
<!--Variant  :         `oci.stackable.tech/super-customer/airflow:1.2.3-stackable26.11-r0001` => Do we even want to offer multiple channels per customer? -->
Variant 1:         `oci.stackable.tech/super-customer/airflow       :1.2.3-stackable26.11-team-a-r0013`
Variant 2:         `oci.stackable.tech/super-customer/airflow       :1.2.3-stackable26.11-security-r0042-team-a-r0000`: 0 customer images since `security-r0042`
Variant 3:         `oci.stackable.tech/super-customer/airflow       :1.2.3-stackable26.11-security-r0042-team-a-r0013`: 13 customer images since `security-r0000`
Variant 4:         `oci.stackable.tech/super-customer/airflow       :1.2.3-stackable26.11-security-r0042-team-a-p0013`: 13 customer image patch series changes since creation
Variant 5:         `oci.stackable.tech/super-customer/airflow-team-a:1.2.3-stackable26.11-security-r0042-p0013`: 13 customer image patch series changes since creation

Variant X:         `oci.stackable.tech/super-customer/airflow       :1.2.3-stackable26.11-security-r0042-team-a-p0013`: 13 customer image patch series changes since creation
Variant X:         `oci.stackable.tech/super-customer/airflow       :1.2.3-stackable26.11-bugfix-r0042-team-a-p0013`: 13 customer image patch series changes since creation

## CRD

```yaml
spec:
  image:
    productVersion: 1.2.3
    # stackableVersionPolicy field is gone
    channel: # optional, defaults to {name: Security, revisionSelector: {exact: {}}}
      stackableProvided: Security/Fix/Enhancement # enum
      # XOR
      customName: team-a # String

      revisionSelector: # optional, defaults to {exact: {}}
        latest: {}
        exact: # optional, defaults to null. If release is not given, default to 0
          "26.11": 42
        # Alternative proposal by Malte:
        # exact: 0 # defaults to 0
        # This also renames "revisionSelector" to "revision"
        # sbernauer and soenkeliebau dislike this alternative, as it breaks on SDP upgrade. E.g. stating "revision: 42" and upgrading from SDP 26.11 -> 27.3 brakes the setup, as it tries to pull the revision 42, which doesn't exist yet.
```

## TODO: Talk about retention

# 6. To branch or not to branch (Maltes proposal) → As of current knowledge this is internal and we can change it later (non-breaking) (edited)

@sbernauers concerns:
Assumption (fictive, based on real stories): openssl (installed as UBI package) changed a function name from `getRandom` to `getRandom2`. HDFS native code links against the openssl shared library and the function `getRandom`. Compilation on UB10 fails because the function `getRandom` is not known. The "fix" is easy: Text-replace getRandom -> getRandom2 in HDFS source code, it now builds on UBI10. *However*, it doesn't compile on UBI9 any more. Doesn't that collide with the approach of storing a single set of patches for any given Hadoop version, that should compile on the last X SDP versions, thus UBI 9 and 10 (maybe even UBI 8 ^^)?
