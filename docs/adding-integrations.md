# Add an issue integration

Checklist compiles providers into the server and integration edge. The API and write-back read a shared, validated metadata registry. Only the edge constructs adapters and handles provider credentials.

1. Add an adapter crate under `server/crates/` implementing [`IssueSource`](../server/crates/checklist-integration-core/src/source.rs). Register its Cargo dependency on the edge and update the [crate map](server/architecture.md). Follow the [provider contract](external-integrations.md) for a stable ID, version, labels, setup methods, allowed hosts, rate limits and capabilities. Return the same manifest from the adapter and its metadata factory.
2. Add one entry to `PROVIDERS` in [catalog.rs](../server/crates/checklist-integration-edge/src/catalog.rs). For example, with the adapter and manifest imported, use

   ```rust
   ProviderPlugin {
       manifest: tracker_manifest,
       source: |client| Arc::new(TrackerSource::with_client(Default::default(), client)),
   },
   ```

   Use the supplied HTTP client for all provider requests. Only Gitea receives the optional pinned client. Keep credentials out of manifests and leave OAuth and GitHub App exchange on the edge. Existing setup methods and action types use the current app layout.
3. Test the adapter with the core conformance suite and offline fixtures. See the [fourth-provider example](../server/crates/checklist-integration-edge/src/catalog/tests.rs). From `server/`, run `cargo test --locked -p checklist-integration-edge --lib catalog::tests` and the affected checks. Verify the card and write-back plan for each supported action and a refused action.

To retire a provider, keep its manifest registered with `enabled: false` so existing tickets stay readable. Stored links and display metadata never grant write access.
