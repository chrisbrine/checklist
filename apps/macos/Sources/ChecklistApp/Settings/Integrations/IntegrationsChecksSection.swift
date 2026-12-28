import ChecklistIntegrations
import ChecklistStyle
import SwiftUI

private enum IntervalPreset: Hashable { case off, hours(Double), custom }

/// Checks section of Settings → Integrations (§2.1).
struct IntegrationsChecksSection: View {
    @Bindable var store: IntegrationsStore
    private static let presets: [Double] = [24, 48, 72, 168]

    var body: some View {
        Section("Checks") {
            statusErrorBanner
            intervalRow
            if store.showingCustomInterval { customIntervalRow }
            if let err = store.intervalError { Text(err).checklistFont(.caption).foregroundStyle(StatusPillColors.foreground(category: "blocked")) }
            lastCheckRow; nextCheckRow; checkActionRow
        }
    }

    @ViewBuilder private var statusErrorBanner: some View {
        if let error = store.sectionErrors[.status] { OwnerIssueBanner(error) { Task { await store.refresh() } } }
    }

    private var intervalRow: some View {
        Picker("Automatic check", selection: intervalSelection) {
            Text("Off").tag(IntervalPreset.off); Text("24 hours").tag(IntervalPreset.hours(24))
            Text("48 hours (default)").tag(IntervalPreset.hours(48)); Text("72 hours").tag(IntervalPreset.hours(72))
            Text("7 days").tag(IntervalPreset.hours(168))
            if let current = store.status.intervalHours, !Self.presets.contains(current) { Text(IntegrationCheckInterval.label(current)).tag(IntervalPreset.hours(current)) }
            Text("Custom…").tag(IntervalPreset.custom)
        }
        .disabled(store.savingInterval || store.isStale)
    }

    private var customIntervalRow: some View {
        HStack(spacing: Spacing.small) {
            TextField(IntegrationCheckInterval.rangeHint, text: $store.customIntervalText).textFieldStyle(.roundedBorder).frame(width: 120)
                .accessibilityLabel("Custom check interval in hours")
            Text("hours").checklistFont(.callout).foregroundStyle(Color.checklistSecondaryText); Spacer()
            Button("Cancel") { store.cancelCustomInterval() }
            Button("Save") { Task { await store.saveCustomInterval() } }.disabled(store.savingInterval || store.isStale)
                .accessibilityIdentifier("integrations.checks.saveCustomInterval")
        }
    }

    @ViewBuilder private var lastCheckRow: some View {
        if let lastRun = store.status.lastRun {
            LabeledContent("Last check") {
                Text(IntegrationCopy.lastCheckLine(lastRun, timeZone: store.timeZone))
                    .checklistFont(.callout).foregroundStyle(Color.checklistSecondaryText)
            }
        }
    }

    @ViewBuilder private var nextCheckRow: some View {
        let isRunning = store.status.activeRun?.state.isActive == true
        let allPaused = store.hasPausedLinks && store.links.allSatisfy { $0.state != .active }
        if !isRunning, !allPaused, store.status.intervalHours != nil, let nextRunAt = store.status.nextRunAt {
            LabeledContent("Next check") {
                Text(IntegrationDateFormat.timestamp(nextRunAt, timeZone: store.timeZone))
                    .checklistFont(.callout).foregroundStyle(Color.checklistSecondaryText)
            }
        }
    }

    @ViewBuilder private var checkActionRow: some View {
        if let activeRun = store.status.activeRun, activeRun.state.isActive {
            activeRunView(activeRun)
        } else {
            ForEach(store.displayedActiveRuns) { run in activeRunView(run) }
            Button("Check all projects now") { Task { await store.startGlobalCheck() } }.disabled(checkAllDisabled)
        }
    }

    private func activeRunView(_ run: IntegrationCheckRun) -> some View {
        VStack(alignment: .leading, spacing: Spacing.compact) {
            Text(IntegrationCopy.activeCheckText(run)).checklistFont(.callout).foregroundStyle(Color.checklistSecondaryText)
            if run.state == .running, run.linksTotal > 0 {
                ProgressView(value: Double(run.linksDone), total: Double(run.linksTotal)).progressViewStyle(.linear)
            } else { ProgressView().controlSize(.small) }
        }
        .accessibilityElement(children: .combine)
        .accessibilityLabel(run.state == .running ? "Checking projects" : IntegrationCopy.activeCheckText(run))
    }

    private var checkAllDisabled: Bool {
        store.startingCheckScope != nil || store.isStale || store.links.allSatisfy { $0.state != .active }
    }

    private var intervalSelection: Binding<IntervalPreset> {
        Binding(
            get: {
                if store.showingCustomInterval { return .custom }
                guard let hours = store.status.intervalHours else { return .off }
                return .hours(hours)
            },
            set: { selection in
                switch selection {
                case .off: store.showingCustomInterval = false; Task { await store.updateInterval(hours: nil) }
                case .hours(let hours): store.showingCustomInterval = false; Task { await store.updateInterval(hours: hours) }
                case .custom: store.customIntervalText = IntegrationCheckInterval.text(store.status.intervalHours ?? 48); store.showingCustomInterval = true
                }
            }
        )
    }
}
