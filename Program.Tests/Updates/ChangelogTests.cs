using System.IO;
using Minecraft;

namespace Minecraft.Tests;

/// <summary>
/// The version history the window shows is written by hand; these keep it
/// readable by the parser and honest about its shape.
/// </summary>
public sealed class ChangelogTests
{
    private static IReadOnlyList<ChangelogEntry> ReadSourceHistory() =>
        ChangelogService.Parse(File.ReadAllText(Path.Combine(AppContext.BaseDirectory, "SourceChangelog.md")));

    [Fact]
    public void SourceChangelog_IsCompleteAndNewestFirst()
    {
        var entries = ReadSourceHistory();

        Assert.NotEmpty(entries);
        Assert.All(entries, entry => Assert.True(entry.Version >= 1, $"version {entry.Version}"));
        for (var index = 1; index < entries.Count; index++)
        {
            Assert.True(
                entries[index].Version < entries[index - 1].Version,
                $"{entries[index].Version} follows {entries[index - 1].Version}; the file lists newest first");
        }
        Assert.All(entries, entry => Assert.False(string.IsNullOrWhiteSpace(entry.Text), $"version {entry.Version}"));
        // One version is one paragraph, and the paragraphs use a plain hyphen.
        Assert.All(entries, entry => Assert.DoesNotContain('\u2014', entry.Text));
        // History starts with the first public release and never skips a number.
        Assert.Equal(1, entries[^1].Version);
        Assert.Equal(entries[0].Version, entries.Count);
    }

    [Fact]
    public void PublisherUsesNewestLauncherEntry()
    {
        var start = new System.Diagnostics.ProcessStartInfo
        {
            FileName = "pwsh",
            RedirectStandardOutput = true,
            UseShellExecute = false,
            CreateNoWindow = true,
            ArgumentList =
            {
                "-NoProfile", "-File", Path.Combine(AppContext.BaseDirectory, "Get-ReleaseNumber.ps1"),
                "-ChangelogPath", Path.Combine(AppContext.BaseDirectory, "SourceChangelog.md")
            }
        };
        using var process = System.Diagnostics.Process.Start(start)!;
        var output = process.StandardOutput.ReadToEnd();
        Assert.True(process.WaitForExit(15_000));
        Assert.Equal(0, process.ExitCode);
        Assert.Equal(ReadSourceHistory()[0].Version.ToString(), output.Trim());
    }

    /// <summary>
    /// A version says two short sentences and stops. This is the window a
    /// player opens to see what changed, not the commit that changed it: the
    /// two most visible things go here and the rest stays in the history.
    /// </summary>
    [Fact]
    public void EveryVersion_IsTwoShortSentences()
    {
        const int limit = 240;
        var seenSentences = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        foreach (var entry in ReadSourceHistory())
        {
            Assert.True(
                entry.Text.Length <= limit,
                $"version {entry.Version} is {entry.Text.Length} characters; {limit} is the most");
            // A full stop ends a sentence when the text ends there or a space
            // follows it; the one inside a file name like `.log.gz` does not.
            var endings = Enumerable.Range(0, entry.Text.Length)
                .Where(index =>
                    entry.Text[index] is '.' or '!' or '?' &&
                    (index == entry.Text.Length - 1 || char.IsWhiteSpace(entry.Text[index + 1])))
                .ToArray();
            Assert.True(
                endings.Length == 2 && endings[^1] == entry.Text.Length - 1,
                $"version {entry.Version} must contain exactly two complete sentences");

            var start = 0;
            foreach (var end in endings)
            {
                var sentence = entry.Text[start..end].Trim();
                Assert.NotEmpty(sentence);
                Assert.True(seenSentences.Add(sentence), $"version {entry.Version} repeats the sentence '{sentence}'");
                start = end + 1;
            }
        }
    }

    [Fact]
    public void Parse_ReadsHeadingsAndBullets()
    {
        const string sample = """
            # Что нового

            ## 3
            - Одна строка описания.

            ## 2
            - Одна строка.
            ## 1
            - Начало.
            """;

        var entries = ChangelogService.Parse(sample);

        Assert.Equal([3, 2, 1], entries.Select(entry => entry.Version).ToArray());
        Assert.Equal("Одна строка описания.", entries[0].Text);
        Assert.Equal("Начало.", entries[2].Text);
    }

    [Theory]
    [InlineData("- orphan bullet")]
    [InlineData("## 2\n## 1\n- a")]
    [InlineData("## 1\n- a\n## 2\n- b")]
    [InlineData("## 2\n- a\n## 2\n- b")]
    [InlineData("## 0\n- a")]
    [InlineData("## x\n- a")]
    [InlineData("## 1\nplain text")]
    [InlineData("## 1\n- ")]
    [InlineData("## 2\n- a\n- b\n## 1\n- c")]
    [InlineData("## 1\n- a \u2014 b")]
    public void Parse_RejectsMalformedInput(string sample)
    {
        Assert.Throws<FormatException>(() => ChangelogService.Parse(sample));
    }

    [Fact]
    public void HistoryIsNotEmbedded_AndMissingCacheReturnsNothing()
    {
        Assert.DoesNotContain("Minecraft.Changelog.md", typeof(ChangelogService).Assembly.GetManifestResourceNames());
        var entries = ChangelogService.LoadCached(Path.Combine(AppContext.BaseDirectory, "missing-history.md"));

        Assert.Empty(entries);
    }
}
