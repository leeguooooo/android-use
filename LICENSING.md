# Licensing scope

Required Notice: Copyright (c) 2026 leeguooooo (https://github.com/leeguooooo/android-use)

The project's original code and documentation are offered under
[PolyForm Shield 1.0.0](LICENSE), except where a separate license or third-party
notice applies. The standard license text is reproduced without modification.
This is source-available software, not an OSI-approved open-source license.
The license permits non-competing uses subject to its terms; it does not prohibit
all commercial use. Its competition restriction includes free competing products.
For uses outside that grant, request separate permission from the copyright holder
through the [project repository](https://github.com/leeguooooo/android-use).

## License metadata

PolyForm Shield 1.0.0 is not in the [SPDX License List](https://spdx.org/licenses/).
The listed PolyForm Noncommercial and Small Business licenses have different terms
and must not be substituted as identifiers for Shield. The Rust manifest therefore
uses `license-file` to reference [LICENSE](LICENSE), and GitHub shows the license
as "Other". Neither changes the license grant.

## Code shared with iphone-use

The control and runtime helpers under `shared/` are synchronized from
[iphone-use](https://github.com/leeguooooo/iphone-use) under the same PolyForm
Shield 1.0.0 terms. Both Required Notice lines in [LICENSE](LICENSE) must be kept.
[shared/manifest.json](shared/manifest.json) records the source commit and hashes.

## Third-party material

Third-party material keeps its own licenses and copyright notices. In particular,
`u2.jar` from openatx/android-uiautomator-server-jar is downloaded unmodified
during setup and is under MIT; its notice is in
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md). Other dependencies retain their
respective upstream licenses.

When distributing binaries that incorporate third-party material, include the
applicable third-party notices as well as the project license and Required Notices.
