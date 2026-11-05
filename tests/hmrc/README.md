HMRC's own artefacts, used only to check Keelson's output in tests. Crown copyright, under the Open Government Licence v3.0.

- `*-2027-v1-0.xsd` and `.xslt`, and `envelope-v2-0-HMRC.xsd`: the RTI 2026 to 2027 Rules Implementation Mechanism v1.0, from the [technical specifications](https://www.gov.uk/government/publications/real-time-information-internet-submissions-2026-to-2027-technical-specifications). The envelope's signature import points at `xmldsig-stub.xsd` here, so tests need no network. Nothing else is changed.
- `irmarkexample-*.xml`: the worked examples from [HMRC IRmark for gateway protocol services](https://www.gov.uk/government/publications/hmrc-irmark-for-gateway-protocol-services).

When a new tax year's pack comes out, the FPS and EPS need updating to it. HMRC accepts each year's schema only for that year.
