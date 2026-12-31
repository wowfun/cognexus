using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.CommandPalette.Extensions;
using Microsoft.CommandPalette.Extensions.Toolkit;

namespace CnxCmdPal.Pages;

internal sealed partial class CnxSearchPage : DynamicListPage, IDisposable
{
    private static readonly TimeSpan DefaultDebounceDelay = TimeSpan.FromMilliseconds(240);
    private static readonly TimeSpan SearchTimeout = TimeSpan.FromSeconds(5);

    private readonly ICnxCliClient _cli;
    private readonly TimeSpan _debounceDelay;
    private readonly Lock _searchLock = new();
    private CancellationTokenSource? _debounceCts;
    private CancellationTokenSource? _inFlightCts;
    private readonly List<IDisposable> _ownedDisposables = [];
    private IListItem[] _items = [];
    private bool _disposed;

    public CnxSearchPage(ICnxCliClient cli, TimeSpan? debounceDelay = null)
    {
        _cli = cli;
        _debounceDelay = debounceDelay ?? DefaultDebounceDelay;
        Icon = new IconInfo("\uE721");
        Name = "CogNexus Lookup";
        Title = "CogNexus Concept & Concordance Search";
        PlaceholderText = "Type a concept title, alias, or concordance phrase...";
        ShowDetails = true;
    }

    public override IListItem[] GetItems()
    {
        lock (_searchLock)
        {
            return _items;
        }
    }

    public override void UpdateSearchText(string oldSearch, string newSearch)
    {
        if (string.Equals(oldSearch, newSearch, StringComparison.Ordinal))
        {
            return;
        }

        if (string.IsNullOrWhiteSpace(newSearch))
        {
            CancellationTokenSource? oldDebounce;
            CancellationTokenSource? oldInFlight;
            List<IDisposable> oldOwned;
            lock (_searchLock)
            {
                if (_disposed)
                {
                    return;
                }

                oldDebounce = _debounceCts;
                _debounceCts = null;
                oldInFlight = _inFlightCts;
                _inFlightCts = null;
                _items = [];
                oldOwned = [.. _ownedDisposables];
                _ownedDisposables.Clear();
                IsLoading = false;
            }

            oldDebounce?.Cancel();
            oldDebounce?.Dispose();
            oldInFlight?.Cancel();
            oldInFlight?.Dispose();
            DisposeOwnedPages(oldOwned);
            RaiseItemsChanged(0);
            return;
        }

        var nextDebounce = new CancellationTokenSource();
        CancellationTokenSource? previousDebounce;
        lock (_searchLock)
        {
            if (_disposed)
            {
                nextDebounce.Dispose();
                return;
            }

            previousDebounce = _debounceCts;
            _debounceCts = nextDebounce;
            IsLoading = true;
        }

        previousDebounce?.Cancel();
        previousDebounce?.Dispose();

        _ = RunDebouncedSearchAsync(newSearch.Trim(), nextDebounce);
    }

    private async Task RunDebouncedSearchAsync(
        string query,
        CancellationTokenSource debounceCts)
    {
        try
        {
            if (_debounceDelay > TimeSpan.Zero)
            {
                await Task.Delay(_debounceDelay, debounceCts.Token).ConfigureAwait(false);
            }
        }
        catch (OperationCanceledException)
        {
            return;
        }

        var searchCts = new CancellationTokenSource();
        CancellationTokenSource? supersededInFlight;
        lock (_searchLock)
        {
            if (_disposed || !ReferenceEquals(_debounceCts, debounceCts))
            {
                searchCts.Dispose();
                return;
            }

            _debounceCts = null;
            supersededInFlight = _inFlightCts;
            _inFlightCts = searchCts;
        }

        debounceCts.Dispose();
        supersededInFlight?.Cancel();
        supersededInFlight?.Dispose();

        await ExecuteSettledSearchAsync(query, searchCts).ConfigureAwait(false);
    }

    private async Task ExecuteSettledSearchAsync(
        string query,
        CancellationTokenSource searchCts)
    {
        var searchToken = searchCts.Token;
        List<IDisposable> nextDisposables = [];
        IListItem[] builtItems;

        try
        {
            using var timeoutCts = CancellationTokenSource.CreateLinkedTokenSource(searchToken);
            timeoutCts.CancelAfter(SearchTimeout);

            CnxEnvelope<CnxSearchReport> envelope;
            try
            {
                envelope = await _cli.SearchAsync(query, limit: 18, timeoutCts.Token).ConfigureAwait(false);
            }
            catch (OperationCanceledException) when (!searchToken.IsCancellationRequested)
            {
                builtItems =
                [
                    new ListItem(new CopyTextCommand("cnx doctor"))
                    {
                        Title = "CogNexus search timed out",
                        Subtitle = "cnx.exe did not respond within 5 seconds. Press Enter to copy 'cnx doctor'.",
                    },
                ];
                CommitSearchItems(searchCts, builtItems, nextDisposables);
                return;
            }

            searchToken.ThrowIfCancellationRequested();
            builtItems = BuildListItems(envelope, nextDisposables);
        }
        catch (OperationCanceledException)
        {
            DisposeOwnedPages(nextDisposables);
            return;
        }
        catch (Exception ex)
        {
            builtItems =
            [
                new ListItem(new CopyTextCommand("cnx doctor"))
                {
                    Title = "CogNexus search failed",
                    Subtitle = ex.Message,
                },
            ];
        }

        CommitSearchItems(searchCts, builtItems, nextDisposables);
    }

    private void CommitSearchItems(
        CancellationTokenSource searchCts,
        IListItem[] items,
        List<IDisposable> nextDisposables)
    {
        bool published = false;
        List<IDisposable>? previousDisposables = null;

        lock (_searchLock)
        {
            if (!_disposed && ReferenceEquals(_inFlightCts, searchCts))
            {
                _inFlightCts = null;
                _items = items;
                previousDisposables = [.. _ownedDisposables];
                _ownedDisposables.Clear();
                _ownedDisposables.AddRange(nextDisposables);
                if (_debounceCts is null)
                {
                    IsLoading = false;
                }

                published = true;
            }
        }

        searchCts.Dispose();
        if (published)
        {
            if (previousDisposables is not null)
            {
                DisposeOwnedPages(previousDisposables);
            }

            RaiseItemsChanged(items.Length);
        }
        else
        {
            DisposeOwnedPages(nextDisposables);
        }
    }

    private static void DisposeOwnedPages(List<IDisposable> pages)
    {
        foreach (var d in pages)
        {
            d.Dispose();
        }
    }

    private IListItem[] BuildListItems(
        CnxEnvelope<CnxSearchReport> envelope,
        List<IDisposable> nextDisposables)
    {
        if (!envelope.Ok || envelope.Data is null)
        {
            return
            [
                new ListItem(new NoOpCommand())
                {
                    Title = "Unable to query CogNexus vault",
                    Subtitle = envelope.Message ?? "Verify CNX_VAULT or run `cnx active <vault>`.",
                    MoreCommands =
                    [
                        new CommandContextItem(new CopyTextCommand("cnx sync") { Name = "Copy `cnx sync` Command" }),
                    ],
                },
            ];
        }

        var list = new List<IListItem>();
        foreach (var hit in envelope.Data.ConceptHits)
        {
            var detailPage = new CnxConceptDetailPage(_cli, hit);
            nextDisposables.Add(detailPage);
            var openCmd = new OpenInObsidianCommand(_cli, hit.Id);
            var copyDefCmd = new CopyTextCommand(hit.DefinitionSummary)
            {
                Name = "Copy Definition",
            };

            var aliasSuffix = hit.Aliases.Count > 0
                ? $" ({string.Join(", ", hit.Aliases)})"
                : string.Empty;

            list.Add(new ListItem(detailPage)
            {
                Title = $"{hit.Title}{aliasSuffix}",
                Subtitle = CnxMarkdownFormatting.TruncateSubtitle(hit.DefinitionSummary, 120),
                Details = new Details
                {
                    Title = hit.Title,
                    Body = BuildHitMarkdownPreview(hit),
                },
                MoreCommands =
                [
                    new CommandContextItem(openCmd),
                    new CommandContextItem(copyDefCmd),
                ],
            });
        }

        var hiddenConcepts = envelope.Data.TotalConceptHits - envelope.Data.ConceptHits.Count;
        if (hiddenConcepts > 0)
        {
            list.Add(new ListItem(new NoOpCommand())
            {
                Title = $"+{hiddenConcepts} more matching concept(s)",
                Subtitle = "Refine your search term to narrow results.",
            });
        }

        if (envelope.Data.Concordance is { Passages.Count: > 0 } concordance)
        {
            foreach (var passage in concordance.Passages)
            {
                var openPassageCmd = new OpenInObsidianCommand(_cli, passage.SourceId);
                var breadcrumbTitle = passage.HeadingPath.Count > 0
                    ? $"{passage.SourceTitle} › {string.Join(" › ", passage.HeadingPath)}"
                    : passage.SourceTitle;

                list.Add(new ListItem(openPassageCmd)
                {
                    Title = breadcrumbTitle,
                    Subtitle = CnxMarkdownFormatting.TruncateSubtitle(passage.PlainText, 120),
                    Details = new Details
                    {
                        Title = breadcrumbTitle,
                        Body = CnxMarkdownFormatting.FormatPassageWithHighlightedHits(
                            passage.PlainText,
                            passage.Hits),
                    },
                });
            }

            var hiddenPassages = concordance.SegmentCount - concordance.Passages.Count;
            if (hiddenPassages > 0)
            {
                list.Add(new ListItem(new NoOpCommand())
                {
                    Title = $"+{hiddenPassages} more matching passage(s)",
                    Subtitle = $"{concordance.OccurrenceCount} occurrences across {concordance.SegmentCount} segments.",
                });
            }
        }

        if (list.Count == 0)
        {
            list.Add(new ListItem(new NoOpCommand())
            {
                Title = $"No concepts or passages matched \"{envelope.Data.Query}\"",
                Subtitle = "Try another term or use CogNexus: Quick Capture to record a new note.",
            });
        }

        return list.ToArray();
    }

    internal static string BuildHitMarkdownPreview(CnxConceptHit hit)
    {
        var sb = new StringBuilder();
        sb.AppendLine($"**Path:** {CnxMarkdownFormatting.FormatInlineCodeSpan(hit.Id)}  ");
        sb.AppendLine($"**Inbound links:** {hit.InboundDegree}  ");
        if (hit.Aliases.Count > 0)
        {
            var escapedAliases = new List<string>(hit.Aliases.Count);
            foreach (var alias in hit.Aliases)
            {
                escapedAliases.Add(CnxMarkdownFormatting.EscapeMarkdownProse(alias));
            }

            sb.AppendLine($"**Aliases:** {string.Join(" · ", escapedAliases)}  ");
        }

        sb.AppendLine();
        sb.AppendLine(CnxMarkdownFormatting.EscapeMarkdownProse(hit.DefinitionSummary));
        return sb.ToString();
    }

    public void Dispose()
    {
        CancellationTokenSource? oldDebounce;
        CancellationTokenSource? oldInFlight;
        List<IDisposable> oldOwned;
        lock (_searchLock)
        {
            if (_disposed)
            {
                return;
            }

            _disposed = true;
            oldDebounce = _debounceCts;
            _debounceCts = null;
            oldInFlight = _inFlightCts;
            _inFlightCts = null;
            oldOwned = [.. _ownedDisposables];
            _ownedDisposables.Clear();
        }

        oldDebounce?.Cancel();
        oldDebounce?.Dispose();
        oldInFlight?.Cancel();
        oldInFlight?.Dispose();
        DisposeOwnedPages(oldOwned);
    }
}

internal static class CnxMarkdownFormatting
{
    public static string TruncateSubtitle(string? text, int maxChars)
    {
        if (string.IsNullOrWhiteSpace(text))
        {
            return string.Empty;
        }

        var collapsed = string.Join(
            ' ',
            text.Split(['\r', '\n', '\t'], StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries));
        var cut = Math.Max(0, maxChars);
        if (collapsed.Length <= cut)
        {
            return collapsed;
        }

        if (cut > 0 && char.IsHighSurrogate(collapsed[cut - 1]))
        {
            cut -= 1;
        }

        return string.Concat(collapsed.AsSpan(0, cut), "…");
    }

    public static string FormatInlineCodeSpan(string code)
    {
        if (string.IsNullOrEmpty(code))
        {
            return "``";
        }

        int maxRun = 0;
        int currentRun = 0;
        foreach (var ch in code)
        {
            if (ch == '`')
            {
                currentRun += 1;
                if (currentRun > maxRun)
                {
                    maxRun = currentRun;
                }
            }
            else
            {
                currentRun = 0;
            }
        }

        var fence = new string('`', maxRun + 1);
        var needsPad = code.StartsWith('`') || code.EndsWith('`') || code.StartsWith(' ') || code.EndsWith(' ');
        return needsPad ? $"{fence} {code} {fence}" : $"{fence}{code}{fence}";
    }

    public static string EscapeMarkdownProse(string? text)
    {
        if (string.IsNullOrWhiteSpace(text))
        {
            return string.Empty;
        }

        var sb = new StringBuilder(text.Length + 16);
        bool atLineStart = true;
        foreach (var ch in text)
        {
            if (ch is '\r' or '\n')
            {
                sb.Append(ch);
                atLineStart = true;
                continue;
            }

            bool escaped = false;
            if (atLineStart && ch is not (' ' or '\t'))
            {
                if (ch is '#' or '>' or '-' or '+' or '*')
                {
                    sb.Append('\\');
                    escaped = true;
                }

                atLineStart = false;
            }

            if (!escaped && ch is '\\' or '`' or '*' or '[' or ']' or '<' or '>' or '|' or '~')
            {
                sb.Append('\\');
            }

            sb.Append(ch);
        }

        return sb.ToString();
    }

    public static string FormatPassageWithHighlightedHits(
        string plainText,
        IReadOnlyList<CnxConcordanceHitSpan>? hits)
    {
        if (string.IsNullOrWhiteSpace(plainText))
        {
            return string.Empty;
        }

        if (hits is null || hits.Count == 0)
        {
            return EscapeMarkdownProse(plainText);
        }

        // `plain_start` / `plain_end` from `cnx-core` are UTF-8 byte offsets into `plain_text`.
        var utf8 = Encoding.UTF8.GetBytes(plainText);
        var sb = new StringBuilder(plainText.Length + hits.Count * 6);
        int cursor = 0;

        foreach (var hit in hits)
        {
            int hs = Math.Clamp(hit.PlainStart, 0, utf8.Length);
            int he = Math.Clamp(hit.PlainEnd, 0, utf8.Length);
            if (he <= hs || hs < cursor)
            {
                continue;
            }

            if (hs > cursor)
            {
                sb.Append(EscapeMarkdownProse(Encoding.UTF8.GetString(utf8, cursor, hs - cursor)));
            }

            var matched = Encoding.UTF8.GetString(utf8, hs, he - hs);
            sb.Append("**");
            sb.Append(EscapeMarkdownProse(matched));
            sb.Append("**");
            cursor = he;
        }

        if (cursor < utf8.Length)
        {
            sb.Append(EscapeMarkdownProse(Encoding.UTF8.GetString(utf8, cursor, utf8.Length - cursor)));
        }

        return sb.ToString();
    }
}

internal sealed partial class CnxConceptDetailPage : ContentPage, IDisposable
{
    private readonly ICnxCliClient _cli;
    private readonly CnxConceptHit _hit;
    private readonly Lock _contentLock = new();
    private CancellationTokenSource? _loadCts;
    private string _markdown;
    private int _loadState; // 0 = idle, 1 = in_flight, 2 = loaded, 3 = failed (manual retry only)
    private bool _disposed;

    public CnxConceptDetailPage(ICnxCliClient cli, CnxConceptHit hit)
    {
        _cli = cli;
        _hit = hit;
        var safeTitle = CnxMarkdownFormatting.EscapeMarkdownProse(hit.Title);
        var safeSummary = CnxMarkdownFormatting.EscapeMarkdownProse(hit.DefinitionSummary);
        _markdown = $"# {safeTitle}\n\n{safeSummary}\n\n_Loading full note…_";
        Name = "View Concept";
        Title = hit.Title;
        Icon = new IconInfo("\uE736");
        Commands =
        [
            new CommandContextItem(new OpenInObsidianCommand(cli, hit.Id)),
            new CommandContextItem(new CopyTextCommand(hit.DefinitionSummary) { Name = "Copy Definition" }),
            new CommandContextItem(new RetryLoadConceptCommand(this)),
        ];
    }

    private sealed partial class RetryLoadConceptCommand : InvokableCommand
    {
        private readonly CnxConceptDetailPage _owner;

        public RetryLoadConceptCommand(CnxConceptDetailPage owner)
        {
            _owner = owner;
            Name = "Retry Loading Note";
            Icon = new IconInfo("\uE72C");
        }

        public override ICommandResult Invoke()
        {
            _owner.RetryLoad();
            return CommandResult.KeepOpen();
        }
    }

    internal void RetryLoad()
    {
        var prev = Interlocked.CompareExchange(ref _loadState, 0, 3);
        if (prev != 3)
        {
            return;
        }

        var safeTitle = CnxMarkdownFormatting.EscapeMarkdownProse(_hit.Title);
        var safeSummary = CnxMarkdownFormatting.EscapeMarkdownProse(_hit.DefinitionSummary);
        lock (_contentLock)
        {
            if (_disposed)
            {
                return;
            }

            _markdown = $"# {safeTitle}\n\n{safeSummary}\n\n_Retrying full note…_";
        }

        RaiseItemsChanged(1);
    }

    public override IContent[] GetContent()
    {
        if (Interlocked.CompareExchange(ref _loadState, 1, 0) == 0)
        {
            _ = LoadFullCardAsync();
        }

        lock (_contentLock)
        {
            return [new MarkdownContent(_markdown)];
        }
    }

    private async Task LoadFullCardAsync()
    {
        var cts = new CancellationTokenSource(TimeSpan.FromSeconds(5));
        lock (_contentLock)
        {
            if (_disposed)
            {
                cts.Dispose();
                return;
            }

            _loadCts?.Cancel();
            _loadCts?.Dispose();
            _loadCts = cts;
        }

        var safeTitle = CnxMarkdownFormatting.EscapeMarkdownProse(_hit.Title);
        var safeSummary = CnxMarkdownFormatting.EscapeMarkdownProse(_hit.DefinitionSummary);
        string nextMarkdown;
        bool succeeded = false;

        try
        {
            try
            {
                var res = await _cli.GetCardAsync(_hit.Id, cts.Token).ConfigureAwait(false);
                if (res.Ok && res.Data is { } outcome)
                {
                    if (outcome.Card is { } card)
                    {
                        var md = new StringBuilder();
                        md.AppendLine($"# {CnxMarkdownFormatting.EscapeMarkdownProse(card.Title)}");
                        if (card.Aliases.Count > 0)
                        {
                            var safeAliases = new List<string>(card.Aliases.Count);
                            foreach (var a in card.Aliases)
                            {
                                safeAliases.Add(CnxMarkdownFormatting.EscapeMarkdownProse(a));
                            }

                            md.AppendLine($"*Aliases:* {string.Join(", ", safeAliases)}");
                            md.AppendLine();
                        }

                        if (!string.IsNullOrWhiteSpace(card.Description))
                        {
                            md.AppendLine($"> {CnxMarkdownFormatting.EscapeMarkdownProse(card.Description)}");
                            md.AppendLine();
                        }

                        // `RawBody` is rendered intentionally as Markdown in this note reader surface.
                        var cleanBody = StripYamlFrontmatter(card.RawBody);
                        if (!string.IsNullOrWhiteSpace(cleanBody))
                        {
                            md.AppendLine(cleanBody);
                        }

                        nextMarkdown = md.ToString();
                        succeeded = true;
                    }
                    else if (string.Equals(outcome.Outcome, "ambiguous", StringComparison.OrdinalIgnoreCase))
                    {
                        var md = new StringBuilder();
                        md.AppendLine($"# Ambiguous Term: {safeTitle}");
                        md.AppendLine();
                        md.AppendLine("Multiple concept notes matched this identifier:");
                        foreach (var cand in outcome.Candidates)
                        {
                            md.AppendLine($"- {CnxMarkdownFormatting.FormatInlineCodeSpan(cand)}");
                        }

                        nextMarkdown = md.ToString();
                        succeeded = true;
                    }
                    else if (string.Equals(outcome.Outcome, "concordance_fallback", StringComparison.OrdinalIgnoreCase))
                    {
                        var md = new StringBuilder();
                        md.AppendLine($"# {safeTitle}");
                        md.AppendLine();
                        md.AppendLine("> This note was moved, renamed, or removed since the search snapshot.");
                        if (outcome.Concordance is { Passages.Count: > 0 } conc)
                        {
                            md.AppendLine();
                            md.AppendLine($"**Corpus Concordance** ({conc.OccurrenceCount} occurrences across {conc.SegmentCount} segments):");
                            foreach (var p in conc.Passages)
                            {
                                md.AppendLine();
                                md.AppendLine($"- **{CnxMarkdownFormatting.EscapeMarkdownProse(p.SourceTitle)}** (L{p.StartLine}–L{p.EndLine}):");
                                md.AppendLine($"  {CnxMarkdownFormatting.FormatPassageWithHighlightedHits(p.PlainText, p.Hits)}");
                            }
                        }

                        nextMarkdown = md.ToString();
                        succeeded = true;
                    }
                    else
                    {
                        nextMarkdown =
                            $"# {safeTitle}\n\n{safeSummary}\n\n> Full concept card unavailable (outcome: {CnxMarkdownFormatting.FormatInlineCodeSpan(outcome.Outcome)}). Use **Retry Loading Note** to try again.";
                    }
                }
                else
                {
                    var err = string.IsNullOrWhiteSpace(res.Message) ? "CLI lookup failed." : res.Message;
                    nextMarkdown =
                        $"# {safeTitle}\n\n{safeSummary}\n\n> Could not load full note: {CnxMarkdownFormatting.EscapeMarkdownProse(err)} Use **Retry Loading Note** to try again.";
                }
            }
            catch (OperationCanceledException)
            {
                lock (_contentLock)
                {
                    if (_disposed)
                    {
                        return;
                    }
                }

                nextMarkdown =
                    $"# {safeTitle}\n\n{safeSummary}\n\n> Timed out after 5 seconds loading full note body. Use **Retry Loading Note** to try again.";
            }
            catch (Exception ex)
            {
                nextMarkdown =
                    $"# {safeTitle}\n\n{safeSummary}\n\n> Error loading full note: {CnxMarkdownFormatting.EscapeMarkdownProse(ex.Message)} Use **Retry Loading Note** to try again.";
            }

            bool shouldNotify = false;
            lock (_contentLock)
            {
                if (!_disposed)
                {
                    _markdown = nextMarkdown;
                    shouldNotify = true;
                }
            }

            // Transition to terminal `3` (failed) rather than `0` so `RaiseItemsChanged(1)` -> `GetContent()`
            // cannot trigger an infinite CLI spawn loop on persistent errors or timeouts.
            Interlocked.Exchange(ref _loadState, succeeded ? 2 : 3);

            if (shouldNotify)
            {
                RaiseItemsChanged(1);
            }
        }
        finally
        {
            lock (_contentLock)
            {
                if (ReferenceEquals(_loadCts, cts))
                {
                    _loadCts = null;
                }
            }

            cts.Dispose();
        }
    }

    internal static string StripYamlFrontmatter(string? raw)
    {
        if (string.IsNullOrEmpty(raw))
        {
            return string.Empty;
        }

        var span = raw.AsSpan();
        if (span.Length > 0 && span[0] == '\uFEFF')
        {
            span = span[1..];
        }

        var firstNewline = span.IndexOf('\n');
        if (firstNewline < 0)
        {
            return span.ToString();
        }

        var firstLine = span[..firstNewline].TrimEnd(" \t\r");
        if (!firstLine.SequenceEqual("---"))
        {
            return span.ToString();
        }

        var pos = firstNewline + 1;
        while (pos < span.Length)
        {
            var rest = span[pos..];
            var relNewline = rest.IndexOf('\n');
            var lineLen = relNewline >= 0 ? relNewline + 1 : rest.Length;
            var lineTrimmed = rest[..lineLen].TrimEnd(" \t\r\n");
            pos += lineLen;

            if (lineTrimmed.SequenceEqual("---") || lineTrimmed.SequenceEqual("..."))
            {
                return span[pos..].TrimStart("\r\n").ToString();
            }
        }

        return span.ToString();
    }

    public void Dispose()
    {
        CancellationTokenSource? cts;
        lock (_contentLock)
        {
            if (_disposed)
            {
                return;
            }

            _disposed = true;
            cts = _loadCts;
            _loadCts = null;
        }

        cts?.Cancel();
        cts?.Dispose();
    }
}

internal sealed partial class OpenInObsidianCommand : InvokableCommand
{
    private readonly ICnxCliClient _cli;
    private readonly string _noteId;
    private int _inFlight;

    public OpenInObsidianCommand(ICnxCliClient cli, string noteId)
    {
        _cli = cli;
        _noteId = noteId;
        Name = "Open in Obsidian";
        Icon = new IconInfo("\uE8A7");
    }

    public override ICommandResult Invoke()
    {
        if (Interlocked.CompareExchange(ref _inFlight, 1, 0) != 0)
        {
            return CommandResult.Dismiss();
        }

        _ = LaunchInBackgroundAsync();
        return CommandResult.Dismiss();
    }

    private async Task LaunchInBackgroundAsync()
    {
        try
        {
            // Fast URI resolution: `cnx open --dry-run-uri --json` resolves the vault-bound
            // `obsidian://open?path=...` URI from the local index without invoking `Obsidian.com`,
            // then hands it directly to Windows ShellExecute so the note is never opened twice.
            using var dryCts = new CancellationTokenSource(TimeSpan.FromSeconds(3));
            var dryRes = await _cli
                .OpenInObsidianAsync(_noteId, dryRunUri: true, dryCts.Token)
                .ConfigureAwait(false);
            if (dryRes.Ok
                && dryRes.Data?.Uri is { Length: > 0 } uri
                && uri.StartsWith("obsidian://", StringComparison.OrdinalIgnoreCase))
            {
                Process.Start(new ProcessStartInfo(uri) { UseShellExecute = true });
                return;
            }

            var (dryOk, dryMsg) = ClassifyOpenOutcome(_noteId, dryRes);
            if (!dryOk && !string.IsNullOrEmpty(dryMsg))
            {
                Debug.WriteLine($"[CnxCmdPal] Fast URI open unavailable for '{_noteId}': {dryMsg}");
            }

            using var fullCts = new CancellationTokenSource(TimeSpan.FromSeconds(6));
            var fullRes = await _cli
                .OpenInObsidianAsync(_noteId, dryRunUri: false, fullCts.Token)
                .ConfigureAwait(false);
            var (ok, msg) = ClassifyOpenOutcome(_noteId, fullRes);
            if (!ok && !string.IsNullOrEmpty(msg))
            {
                Debug.WriteLine($"[CnxCmdPal] {msg}");
            }
        }
        catch (Exception ex)
        {
            Debug.WriteLine($"[CnxCmdPal] Obsidian launch error for '{_noteId}': {ex.Message}");
        }
        finally
        {
            Interlocked.Exchange(ref _inFlight, 0);
        }
    }

    internal static (bool Succeeded, string? UserMessage) ClassifyOpenOutcome(
        string noteId,
        CnxEnvelope<CnxOpenOutcome> res)
    {
        if (res.Data is { } outcome)
        {
            if (outcome.UsedUriFallback
                || string.Equals(outcome.State, "succeeded", StringComparison.OrdinalIgnoreCase)
                || string.Equals(outcome.State, "starting", StringComparison.OrdinalIgnoreCase))
            {
                return (true, null);
            }

            if (string.Equals(outcome.State, "timeout_outcome_unknown", StringComparison.OrdinalIgnoreCase))
            {
                return (
                    false,
                    $"Obsidian did not confirm opening '{noteId}' before timeout. Check Obsidian before retrying.");
            }

            if (string.Equals(outcome.State, "not_installed", StringComparison.OrdinalIgnoreCase))
            {
                return (
                    false,
                    $"Obsidian 1.12+ CLI was not found and URI fallback was disabled while opening '{noteId}'.");
            }

            if (string.Equals(outcome.State, "cli_disabled", StringComparison.OrdinalIgnoreCase))
            {
                return (
                    false,
                    $"Obsidian CLI integration is disabled in Obsidian Settings while opening '{noteId}'.");
            }

            if (string.Equals(outcome.State, "exec_failed", StringComparison.OrdinalIgnoreCase))
            {
                var stderr = outcome.Stderr?.Trim();
                return (
                    false,
                    !string.IsNullOrEmpty(stderr)
                        ? stderr
                        : $"Obsidian CLI failed while opening '{noteId}'.");
            }
        }

        var fallback = !string.IsNullOrWhiteSpace(res.Message)
            ? res.Message
            : $"Failed to open '{noteId}' in Obsidian.";
        return (false, fallback);
    }
}
