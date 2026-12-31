using System;
using System.Collections.Concurrent;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;
using CnxCmdPal.Pages;
using Microsoft.CommandPalette.Extensions;
using Microsoft.CommandPalette.Extensions.Toolkit;
using Xunit;

namespace CnxCmdPal.Tests;

public sealed class CmdPalContractTests
{
    private sealed class FakeCliClient : ICnxCliClient
    {
        public ConcurrentQueue<string> SearchQueries { get; } = new();

        public Task<CnxEnvelope<CnxSearchReport>> SearchAsync(
            string query,
            int limit,
            CancellationToken cancellationToken)
        {
            SearchQueries.Enqueue(query);
            return Task.FromResult(new CnxEnvelope<CnxSearchReport>
            {
                Ok = true,
                ExitCode = 0,
                Data = new CnxSearchReport
                {
                    Query = query,
                    TotalConceptHits = 1,
                    ConceptHits =
                    [
                        new CnxConceptHit
                        {
                            Id = "docs/Core Concept.md",
                            Title = "Core Concept",
                            Aliases = ["Primitive"],
                            DefinitionSummary = "Foundational cognitive unit.",
                            InboundDegree = 4,
                        },
                    ],
                    Concordance = new CnxConcordanceReport
                    {
                        OccurrenceCount = 5,
                        SegmentCount = 3,
                        Passages =
                        [
                            new CnxConcordancePassage
                            {
                                SourceId = "docs/Architecture.md",
                                SourceTitle = "Architecture",
                                HeadingPath = ["Storage", "SQLite"],
                                StartLine = 42,
                                EndLine = 45,
                                PlainText = "Core Concept anchors every segment.",
                                Hits =
                                [
                                    new CnxConcordanceHitSpan
                                    {
                                        PlainStart = 0,
                                        PlainEnd = 12,
                                        MatchedSlice = "Core Concept",
                                    },
                                ],
                            },
                        ],
                    },
                },
            });
        }

        public Task<CnxEnvelope<CnxGetOutcome>> GetCardAsync(
            string idOrTerm,
            CancellationToken cancellationToken)
        {
            return Task.FromResult(new CnxEnvelope<CnxGetOutcome>
            {
                Ok = true,
                ExitCode = 0,
                Data = new CnxGetOutcome
                {
                    Outcome = "concept",
                    Card = new CnxConceptCard
                    {
                        Title = "Core Concept",
                        Description = "Foundational cognitive unit.",
                        RawBody = "---\ndescription: Foundational cognitive unit.\n---\nBody text.\n",
                    },
                },
            });
        }

        public Task<CnxEnvelope<CnxOpenOutcome>> OpenInObsidianAsync(
            string idOrTerm,
            bool dryRunUri,
            CancellationToken cancellationToken)
        {
            return Task.FromResult(new CnxEnvelope<CnxOpenOutcome>
            {
                Ok = true,
                ExitCode = 0,
                Data = new CnxOpenOutcome
                {
                    State = "succeeded",
                    UsedUriFallback = dryRunUri,
                    Uri = dryRunUri ? "obsidian://open?path=C%3A%2Fvault%2Fdocs%2FCore%20Concept.md" : null,
                },
            });
        }

        public TaskCompletionSource<CnxEnvelope<CnxCaptureOutcome>>? DelayedCapture;
        public int CaptureCalls;

        public Task<CnxEnvelope<CnxCaptureOutcome>> CaptureAsync(
            string text,
            string? targetFile,
            bool allowPublicWrite,
            CancellationToken cancellationToken)
        {
            Interlocked.Increment(ref CaptureCalls);
            if (DelayedCapture is not null) return DelayedCapture.Task.WaitAsync(cancellationToken);
            return Task.FromResult(new CnxEnvelope<CnxCaptureOutcome>
            {
                Ok = true,
                ExitCode = 0,
                Data = new CnxCaptureOutcome
                {
                    RelPath = targetFile ?? "Inbox.md",
                },
            });
        }
    }

    [Fact]
    public async Task TrailingDebounceCoalescesRapidKeystrokesIntoSingleSearchCall()
    {
        var fake = new FakeCliClient();
        using var page = new CnxSearchPage(fake, TimeSpan.FromMilliseconds(90));

        string prev = string.Empty;
        foreach (var partial in new[] { "c", "co", "cog", "cogn", "cogne", "cognex", "cognexu", "cognexus" })
        {
            page.UpdateSearchText(prev, partial);
            prev = partial;
        }

        // Before the 90 ms quiet window elapses, zero CLI spawns may occur.
        Assert.Empty(fake.SearchQueries);

        await Task.Delay(220);

        Assert.Single(fake.SearchQueries);
        Assert.True(fake.SearchQueries.TryDequeue(out var settled));
        Assert.Equal("cognexus", settled);

        var items = page.GetItems();
        // 1 concept hit + 1 concordance passage + "+2 more matching passage(s)" row = 3 items
        Assert.Equal(3, items.Length);
        Assert.Contains("Architecture › Storage › SQLite", items[1].Title);
        Assert.Contains("+2 more matching passage(s)", items[2].Title);
    }

    [Fact]
    public async Task ClearingSearchToBlankCancelsPendingDebounceWithoutSpawningCli()
    {
        var fake = new FakeCliClient();
        using var page = new CnxSearchPage(fake, TimeSpan.FromMilliseconds(100));

        page.UpdateSearchText(string.Empty, "alpha");
        page.UpdateSearchText("alpha", "   ");

        await Task.Delay(180);

        Assert.Empty(fake.SearchQueries);
        Assert.Empty(page.GetItems());
        Assert.False(page.IsLoading);
    }

    [Fact]
    public void SourceGeneratedJsonContextDeserializesConcordanceCountsAndUtf8HitSpans()
    {
        const string json = """
        {
          "schema_version": 1,
          "ok": true,
          "data": {
            "query": "认知",
            "total_concept_hits": 0,
            "concept_hits": [],
            "concordance": {
              "occurrence_count": 4,
              "segment_count": 2,
              "passages": [
                {
                  "source_id": "docs/CogNexus.md",
                  "source_title": "CogNexus",
                  "heading_path": ["Overview"],
                  "start_line": 10,
                  "end_line": 12,
                  "plain_text": "面向认知与概念的知识库",
                  "hits": [
                    {
                      "plain_start": 6,
                      "plain_end": 12,
                      "matched_slice": "认知"
                    }
                  ]
                }
              ]
            }
          }
        }
        """;

        var env = JsonSerializer.Deserialize(json, CnxJsonContext.Default.CnxEnvelopeCnxSearchReport);
        Assert.NotNull(env);
        Assert.True(env!.Ok);
        var conc = env.Data!.Concordance!;
        Assert.Equal(4, conc.OccurrenceCount);
        Assert.Equal(2, conc.SegmentCount);
        Assert.Single(conc.Passages);

        // "面向" is 6 UTF-8 bytes, "认知" is bytes 6..12.
        var highlighted = CnxMarkdownFormatting.FormatPassageWithHighlightedHits(
            conc.Passages[0].PlainText,
            conc.Passages[0].Hits);
        Assert.Equal("面向**认知**与概念的知识库", highlighted);
    }

    [Fact]
    public void ClassifyOpenOutcomeDistinguishesAllSixBridgeStates()
    {
        static CnxEnvelope<CnxOpenOutcome> Make(string state, bool fallback = false, string? stderr = null) =>
            new()
            {
                Ok = true,
                ExitCode = state is "succeeded" or "starting" || fallback ? 0 : 1,
                Data = new CnxOpenOutcome
                {
                    State = state,
                    UsedUriFallback = fallback,
                    Stderr = stderr,
                },
            };

        Assert.True(OpenInObsidianCommand.ClassifyOpenOutcome("Alpha", Make("succeeded")).Succeeded);
        Assert.True(OpenInObsidianCommand.ClassifyOpenOutcome("Alpha", Make("starting")).Succeeded);
        Assert.True(OpenInObsidianCommand.ClassifyOpenOutcome("Alpha", Make("not_installed", fallback: true)).Succeeded);

        var timeout = OpenInObsidianCommand.ClassifyOpenOutcome("Alpha", Make("timeout_outcome_unknown"));
        Assert.False(timeout.Succeeded);
        Assert.Contains("Check Obsidian before retrying", timeout.UserMessage);

        var missing = OpenInObsidianCommand.ClassifyOpenOutcome("Alpha", Make("not_installed"));
        Assert.False(missing.Succeeded);
        Assert.Contains("not found", missing.UserMessage);

        var disabled = OpenInObsidianCommand.ClassifyOpenOutcome("Alpha", Make("cli_disabled"));
        Assert.False(disabled.Succeeded);
        Assert.Contains("disabled", disabled.UserMessage);

        var failed = OpenInObsidianCommand.ClassifyOpenOutcome("Alpha", Make("exec_failed", stderr: "vault locked"));
        Assert.False(failed.Succeeded);
        Assert.Equal("vault locked", failed.UserMessage);
    }

    [Theory]
    [InlineData("""{"captureText":" Note ","targetFile":"Inbox.md","allowPublicWrite":"true"}""", "Inbox.md", true)]
    [InlineData("""{"captureText":" Note ","targetFile":"Inbox.md","allowPublicWrite":true}""", "Inbox.md", true)]
    [InlineData("""{"captureText":" Note ","targetFile":"","allowPublicWrite":"false"}""", null, false)]
    [InlineData("""{"captureText":" Note ","allowPublicWrite":false}""", null, false)]
    public void CaptureFormAcceptsBothBooleanAndStringAllowPublicWrite(
        string json,
        string? expectedTarget,
        bool expectedAllow)
    {
        Assert.True(CnxCaptureForm.TryParseFormInputs(json, out var text, out var target, out var allow));
        Assert.Equal("Note", text);
        Assert.Equal(expectedTarget, target);
        Assert.Equal(expectedAllow, allow);
    }

    [Fact]
    public void StripYamlFrontmatterAndMarkdownEscapingPreserveCodeAndProseSafety()
    {
        var stripped = CnxConceptDetailPage.StripYamlFrontmatter(
            "\uFEFF---\ntitle: Demo\n---\r\n# Body Heading\nContent");
        Assert.Equal("# Body Heading\nContent", stripped);

        var codeSpan = CnxMarkdownFormatting.FormatInlineCodeSpan("docs/`weird`.md");
        Assert.Equal("``docs/`weird`.md``", codeSpan);

        // Mid-line C# and snake_case must remain readable without spurious backslashes.
        var prose = CnxMarkdownFormatting.EscapeMarkdownProse("Uses C# and snake_case with *bold*");
        Assert.Contains("C#", prose);
        Assert.Contains("snake_case", prose);
        Assert.Contains("\\*bold\\*", prose);

        // Leading `*` and `>` must be escaped once, never double-escaped as `\\*` or `\\>`.
        Assert.Equal("\\* item\n\\> quote", CnxMarkdownFormatting.EscapeMarkdownProse("* item\n> quote"));

        // Truncation must never split a UTF-16 surrogate pair (e.g., emoji `🔥` = 2 code units).
        var truncated = CnxMarkdownFormatting.TruncateSubtitle("AB🔥CD", 3);
        Assert.Equal("AB…", truncated);
        Assert.False(char.IsHighSurrogate(truncated[^2]));
    }

    private sealed class FailingCardCliClient : ICnxCliClient
    {
        public int GetCardCalls;
        public bool ShouldFail = true;

        public Task<CnxEnvelope<CnxSearchReport>> SearchAsync(string query, int limit, CancellationToken cancellationToken) =>
            Task.FromResult(new CnxEnvelope<CnxSearchReport> { Ok = false, ErrorCode = "unused" });

        public Task<CnxEnvelope<CnxGetOutcome>> GetCardAsync(string idOrTerm, CancellationToken cancellationToken)
        {
            Interlocked.Increment(ref GetCardCalls);
            if (ShouldFail)
            {
                return Task.FromResult(new CnxEnvelope<CnxGetOutcome>
                {
                    Ok = false,
                    ExitCode = 1,
                    ErrorCode = "vault_error",
                    Message = "simulated failure",
                });
            }

            return Task.FromResult(new CnxEnvelope<CnxGetOutcome>
            {
                Ok = true,
                ExitCode = 0,
                Data = new CnxGetOutcome
                {
                    Outcome = "concept",
                    Card = new CnxConceptCard { Title = "Alpha", RawBody = "Loaded body." },
                },
            });
        }

        public Task<CnxEnvelope<CnxOpenOutcome>> OpenInObsidianAsync(string idOrTerm, bool dryRunUri, CancellationToken cancellationToken) =>
            Task.FromResult(new CnxEnvelope<CnxOpenOutcome> { Ok = false, ErrorCode = "unused" });

        public Task<CnxEnvelope<CnxCaptureOutcome>> CaptureAsync(string text, string? targetFile, bool allowPublicWrite, CancellationToken cancellationToken) =>
            Task.FromResult(new CnxEnvelope<CnxCaptureOutcome>
            {
                Ok = false,
                ExitCode = 1,
                ErrorCode = "public_vault_write_refused",
                Message = "refusing to write to public vault",
            });
    }

    [Fact]
    public async Task ConceptDetailPageDoesNotInfiniteLoopOnFailureAndRetriesOnlyExplicitly()
    {
        var cli = new FailingCardCliClient();
        using var page = new CnxConceptDetailPage(cli, new CnxConceptHit
        {
            Id = "docs/Alpha.md",
            Title = "Alpha",
            DefinitionSummary = "Summary.",
        });

        // Simulate Command Palette calling GetContent() on every ItemsChanged notification.
        page.ItemsChanged += (_, _) => _ = page.GetContent();
        _ = page.GetContent();

        await Task.Delay(120);
        Assert.Equal(1, Volatile.Read(ref cli.GetCardCalls));

        // Explicit retry reloads cleanly once failure clears.
        cli.ShouldFail = false;
        page.RetryLoad();
        await Task.Delay(120);
        Assert.Equal(2, Volatile.Read(ref cli.GetCardCalls));
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void CaptureReadsIndexStatusFromCliEnvelope(bool pending)
    {
        var json = """{"ok":true,"data":{"rel_path":"Daily/Note.md","written_index_pending":""" +
            (pending ? "true" : "false") + "}}";
        var result = JsonSerializer.Deserialize(json, CnxJsonContext.Default.CnxEnvelopeCnxCaptureOutcome);
        Assert.True(result!.Ok);
        Assert.Equal("Daily/Note.md", result.Data!.RelPath);
        Assert.Equal(pending, result.Data.WrittenIndexPending);
    }

    [Fact]
    public async Task SlowCaptureReturnsImmediatelyAndRejectsDuplicateSubmit()
    {
        var delayed = new TaskCompletionSource<CnxEnvelope<CnxCaptureOutcome>>(TaskCreationOptions.RunContinuationsAsynchronously);
        var cli = new FakeCliClient { DelayedCapture = delayed };
        var done = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        int refreshes = 0;
        var form = new CnxCaptureForm(cli, () =>
        {
            if (Interlocked.Increment(ref refreshes) == 2) done.TrySetResult();
        });
        const string input = """{"captureText":"A note"}""";
        var submit = Task.Run(() => form.SubmitForm(input, ""));
        try
        {
            Assert.Equal(CommandResultKind.KeepOpen, (await submit.WaitAsync(TimeSpan.FromSeconds(1))).Kind);
            form.SubmitForm(input, "");
        }
        finally
        {
            delayed.TrySetResult(new CnxEnvelope<CnxCaptureOutcome>
            {
                Ok = true, Data = new CnxCaptureOutcome { RelPath = "Today.md", WrittenIndexPending = true },
            });
        }
        await done.Task.WaitAsync(TimeSpan.FromSeconds(3));
        Assert.Equal(1, cli.CaptureCalls);
        Assert.Contains("Today.md", form.TemplateJson);
        Assert.Contains("index refresh pending", form.TemplateJson);
        Assert.DoesNotContain("A note", form.TemplateJson);
    }

    [Fact]
    public async Task TimedOutCaptureRestoresTargetAndDraftWithoutPublicWriteConsent()
    {
        var cli = new FakeCliClient
        {
            DelayedCapture = new TaskCompletionSource<CnxEnvelope<CnxCaptureOutcome>>(
                TaskCreationOptions.RunContinuationsAsynchronously),
        };
        var done = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        int refreshes = 0;
        var form = new CnxCaptureForm(cli, () =>
        {
            if (Interlocked.Increment(ref refreshes) == 2) done.TrySetResult();
        });
        form.SubmitForm("""{"captureText":"One\nTwo","targetFile":"Inbox.md","allowPublicWrite":true}""", "");
        cli.DelayedCapture.SetCanceled();
        await done.Task.WaitAsync(TimeSpan.FromSeconds(3));
        using var card = JsonDocument.Parse(form.TemplateJson);
        var body = card.RootElement.GetProperty("body");
        Assert.Contains("timed out", body[0].GetProperty("text").GetString());
        Assert.Equal("One\nTwo", body[1].GetProperty("value").GetString());
        Assert.Equal("Inbox.md", body[2].GetProperty("value").GetString());
        Assert.Equal("false", body[3].GetProperty("value").GetString());
    }

    [Fact]
    public async Task CaptureFormKeepsOpenWhenWriteIsRefused()
    {
        var cli = new FailingCardCliClient();
        var done = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        int refreshes = 0;
        var form = new CnxCaptureForm(cli, () =>
        {
            if (Interlocked.Increment(ref refreshes) == 2) done.TrySetResult();
        });
        var result = form.SubmitForm("""{"captureText":"Important note","allowPublicWrite":false}""", string.Empty);
        Assert.Equal(CommandResultKind.KeepOpen, result.Kind);
        await done.Task.WaitAsync(TimeSpan.FromSeconds(3));
        Assert.Contains("Active vault is public", form.TemplateJson);
        Assert.Contains("Important note", form.TemplateJson);
    }

    [Fact]
    public void SourceGeneratedJsonContextDeserializesEnvelopeMetaAndGetConcordanceFallback()
    {
        const string json = """
        {
          "schema_version": 1,
          "ok": true,
          "meta": {
            "host_os": "windows",
            "vault_id": "v123",
            "index_generation": 7,
            "committed_at_ms": 1700000000000
          },
          "data": {
            "outcome": "concordance_fallback",
            "concordance": {
              "occurrence_count": 2,
              "segment_count": 1,
              "passages": [
                {
                  "source_id": "docs/Notes.md",
                  "source_title": "Notes",
                  "heading_path": [],
                  "start_line": 3,
                  "end_line": 4,
                  "plain_text": "Moved term reference.",
                  "hits": []
                }
              ]
            }
          }
        }
        """;

        var env = JsonSerializer.Deserialize(json, CnxJsonContext.Default.CnxEnvelopeCnxGetOutcome);
        Assert.NotNull(env);
        Assert.Equal(1, env!.SchemaVersion);
        Assert.Equal(7UL, env.Meta!.IndexGeneration);
        Assert.Equal("concordance_fallback", env.Data!.Outcome);
        Assert.Single(env.Data.Concordance!.Passages);
    }
}
