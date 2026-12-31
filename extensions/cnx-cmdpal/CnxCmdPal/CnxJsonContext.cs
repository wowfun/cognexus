using System.Collections.Generic;
using System.Text.Json.Serialization;

namespace CnxCmdPal;

public sealed class CnxSnapshotMeta
{
    [JsonPropertyName("host_os")]
    public string HostOs { get; set; } = string.Empty;

    [JsonPropertyName("vault_id")]
    public string VaultId { get; set; } = string.Empty;

    [JsonPropertyName("index_generation")]
    public ulong IndexGeneration { get; set; }

    [JsonPropertyName("committed_at_ms")]
    public ulong CommittedAtMs { get; set; }
}

public sealed class CnxEnvelope<T>
{
    [JsonPropertyName("schema_version")]
    public int SchemaVersion { get; set; } = 1;

    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("meta")]
    public CnxSnapshotMeta? Meta { get; set; }

    [JsonPropertyName("data")]
    public T? Data { get; set; }

    [JsonPropertyName("error_code")]
    public string? ErrorCode { get; set; }

    [JsonPropertyName("message")]
    public string? Message { get; set; }

    [JsonIgnore]
    public int? ExitCode { get; set; }
}

public sealed class CnxSearchReport
{
    [JsonPropertyName("query")]
    public string Query { get; set; } = string.Empty;

    [JsonPropertyName("total_concept_hits")]
    public int TotalConceptHits { get; set; }

    [JsonPropertyName("concept_hits")]
    public List<CnxConceptHit> ConceptHits { get; set; } = [];

    [JsonPropertyName("concordance")]
    public CnxConcordanceReport? Concordance { get; set; }
}

public sealed class CnxConceptHit
{
    [JsonPropertyName("id")]
    public string Id { get; set; } = string.Empty;

    [JsonPropertyName("title")]
    public string Title { get; set; } = string.Empty;

    [JsonPropertyName("aliases")]
    public List<string> Aliases { get; set; } = [];

    [JsonPropertyName("definition_summary")]
    public string DefinitionSummary { get; set; } = string.Empty;

    [JsonPropertyName("inbound_degree")]
    public int InboundDegree { get; set; }
}

public sealed class CnxConcordanceReport
{
    [JsonPropertyName("occurrence_count")]
    public int OccurrenceCount { get; set; }

    [JsonPropertyName("segment_count")]
    public int SegmentCount { get; set; }

    [JsonPropertyName("passages")]
    public List<CnxConcordancePassage> Passages { get; set; } = [];
}

public sealed class CnxConcordanceHitSpan
{
    [JsonPropertyName("plain_start")]
    public int PlainStart { get; set; }

    [JsonPropertyName("plain_end")]
    public int PlainEnd { get; set; }

    [JsonPropertyName("matched_slice")]
    public string MatchedSlice { get; set; } = string.Empty;
}

public sealed class CnxConcordancePassage
{
    [JsonPropertyName("source_id")]
    public string SourceId { get; set; } = string.Empty;

    [JsonPropertyName("source_title")]
    public string SourceTitle { get; set; } = string.Empty;

    [JsonPropertyName("heading_path")]
    public List<string> HeadingPath { get; set; } = [];

    [JsonPropertyName("start_line")]
    public int StartLine { get; set; }

    [JsonPropertyName("end_line")]
    public int EndLine { get; set; }

    [JsonPropertyName("plain_text")]
    public string PlainText { get; set; } = string.Empty;

    [JsonPropertyName("hits")]
    public List<CnxConcordanceHitSpan> Hits { get; set; } = [];
}

public sealed class CnxGetOutcome
{
    [JsonPropertyName("outcome")]
    public string Outcome { get; set; } = string.Empty;

    [JsonPropertyName("card")]
    public CnxConceptCard? Card { get; set; }

    [JsonPropertyName("candidates")]
    public List<string> Candidates { get; set; } = [];

    [JsonPropertyName("concordance")]
    public CnxConcordanceReport? Concordance { get; set; }
}

public sealed class CnxConceptCard
{
    [JsonPropertyName("title")]
    public string Title { get; set; } = string.Empty;

    [JsonPropertyName("aliases")]
    public List<string> Aliases { get; set; } = [];

    [JsonPropertyName("description")]
    public string? Description { get; set; }

    [JsonPropertyName("raw_body")]
    public string? RawBody { get; set; }
}

public sealed class CnxOpenOutcome
{
    [JsonPropertyName("state")]
    public string State { get; set; } = string.Empty;

    [JsonPropertyName("used_uri_fallback")]
    public bool UsedUriFallback { get; set; }

    [JsonPropertyName("uri")]
    public string? Uri { get; set; }

    [JsonPropertyName("target_rel_path")]
    public string? TargetRelPath { get; set; }

    [JsonPropertyName("stderr")]
    public string? Stderr { get; set; }
}

public sealed class CnxCaptureOutcome
{
    [JsonPropertyName("rel_path")]
    public string RelPath { get; set; } = string.Empty;

    [JsonPropertyName("written_index_pending")]
    public bool WrittenIndexPending { get; set; }

    [JsonPropertyName("index_warning")]
    public string? IndexWarning { get; set; }
}

[JsonSerializable(typeof(CnxEnvelope<CnxSearchReport>))]
[JsonSerializable(typeof(CnxEnvelope<CnxGetOutcome>))]
[JsonSerializable(typeof(CnxEnvelope<CnxOpenOutcome>))]
[JsonSerializable(typeof(CnxEnvelope<CnxCaptureOutcome>))]
internal partial class CnxJsonContext : JsonSerializerContext
{
}
