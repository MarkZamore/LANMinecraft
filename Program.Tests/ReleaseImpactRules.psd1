# Exact paths only. Anything outside the listed components requires the full Release profile.
# Suite dependencies add coverage for linked views and callers of the changed component.
@{
    Always = @(
        'ChangelogTests.SourceChangelog_IsCompleteAndNewestFirst'
        'ChangelogTests.PublisherUsesNewestLauncherEntry'
        'ChangelogTests.EveryVersion_IsTwoShortSentences'
        'ReleaseWorkflowTests.BuildAndVerificationRunIndependently_AndBothGatePublication'
        'ReleaseWorkflowTests.BuildCreatesFullUpdateBeforeStaging_AndPublishUsesThatArtifact'
        'ReleaseWorkflowTests.PublicationRequiresScanEvidenceForTheStagedExecutable'
        'ReleaseWorkflowTests.TheDependencyAudit_IsPartOfEveryRestore'
    )
    Suites = @{
        ReleaseMetadata = @{
            DependsOn = @()
            Methods = @(
                'ChangelogTests.SourceChangelog_IsCompleteAndNewestFirst'
                'ChangelogTests.PublisherUsesNewestLauncherEntry'
                'ChangelogTests.EveryVersion_IsTwoShortSentences'
            )
        }
    }
    Rules = @(
        @{ Paths = @('Program/Changelog.md', 'Program/Get-ReleaseNumber.ps1'); Suites = @('ReleaseMetadata') }
    )
}
