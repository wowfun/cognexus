using System;
using System.Diagnostics;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.CommandPalette.Extensions;
using Microsoft.CommandPalette.Extensions.Toolkit;

namespace CnxCmdPal.Pages;

internal sealed partial class CnxCapturePage : ContentPage
{
    private readonly CnxCaptureForm _form;

    public CnxCapturePage(ICnxCliClient cli)
    {
        _form = new CnxCaptureForm(cli, () => RaiseItemsChanged(1));
        Name = "Quick Capture";
        Title = "CogNexus Quick Capture";
        Icon = new IconInfo("\uE70F");
    }

    public override IContent[] GetContent() => [_form];
}

internal sealed partial class CnxCaptureForm : FormContent
{
    private readonly ICnxCliClient _cli;
    private int _inFlight;
    private readonly Action _refresh;

    public CnxCaptureForm(ICnxCliClient cli, Action refresh)
    {
        _cli = cli;
        _refresh = refresh;
        TemplateJson = CaptureTemplate;
    }

    private const string CaptureTemplate = """
        {
          "$schema": "http://adaptivecards.io/schemas/adaptive-card.json",
          "type": "AdaptiveCard",
          "version": "1.5",
          "body": [
            {
              "type": "TextBlock",
              "text": "Append a note or clipping on a new line to today's daily note in your CogNexus vault.",
              "wrap": true
            },
            {
              "type": "Input.Text",
              "id": "captureText",
              "label": "Note or clipping",
              "placeholder": "e.g. Working memory capacity constrains [[Cognitive Load]] during synthesis...",
              "isMultiline": true,
              "isRequired": true,
              "errorMessage": "Capture text cannot be empty."
            },
            {
              "type": "Input.Text",
              "id": "targetFile",
              "label": "Target relative path (optional)",
              "placeholder": "Defaults to today's daily note (.obsidian/daily-notes.json or Daily/YYYY/YYYY-MM-DD.md)"
            },
            {
              "type": "Input.Toggle",
              "id": "allowPublicWrite",
              "title": "Confirm intentional write if active vault is public",
              "value": "false",
              "valueOn": "true",
              "valueOff": "false"
            }
          ],
          "actions": [
            {
              "type": "Action.Submit",
              "title": "Append to Vault"
            }
          ]
        }
        """;

    private static readonly TimeSpan CaptureTimeout = TimeSpan.FromSeconds(5);

    public override ICommandResult SubmitForm(string inputs, string data)
    {
        if (!TryParseFormInputs(inputs, out var text, out var targetFile, out var allowPublic))
        {
            return CommandResult.KeepOpen();
        }

        if (Interlocked.CompareExchange(ref _inFlight, 1, 0) != 0)
        {
            return CommandResult.ShowToast(new ToastArgs
            {
                Message = "CogNexus capture is already in progress…",
                Result = CommandResult.KeepOpen(),
            });
        }

        TemplateJson = """
            {"type":"AdaptiveCard","version":"1.5","body":[{"type":"TextBlock","text":"Saving capture…"}]}
            """;
        RefreshPage();
        _ = Task.Run(() => CaptureAsync(text, targetFile, allowPublic));
        return CommandResult.KeepOpen();
    }

    private void RefreshPage()
    {
        try { _refresh(); }
        catch (Exception ex) { Debug.WriteLine($"[CnxCmdPal] Capture page unavailable: {ex.Message}"); }
    }

    private async Task CaptureAsync(string text, string? targetFile, bool allowPublic)
    {
        var saved = false;
        string message;
        try
        {
            using var cts = new CancellationTokenSource(CaptureTimeout);
            var outcome = await _cli.CaptureAsync(text, targetFile, allowPublic, cts.Token).ConfigureAwait(false);
            saved = outcome.Ok;
            if (saved)
            {
                var path = outcome.Data?.RelPath;
                var destination = string.IsNullOrWhiteSpace(path) ? targetFile ?? "today's daily note" : path;
                var suffix = outcome.Data?.WrittenIndexPending == true
                    ? (!string.IsNullOrWhiteSpace(outcome.Data.IndexWarning)
                        ? $" (index refresh pending: {outcome.Data.IndexWarning.Trim()})"
                        : " (index refresh pending)")
                    : string.Empty;
                message = $"Captured into {destination}{suffix}.";
            }
            else
            {
                message = FormatCaptureError(outcome);
            }
        }
        catch (OperationCanceledException)
        {
            message = "Capture timed out. Check the destination before retrying.";
        }
        catch (Exception ex)
        {
            message = $"CogNexus capture failed: {ex.Message}";
        }

        // Restore the draft on failure. Public-write consent is single-use.
        try
        {
            var card = JsonNode.Parse(CaptureTemplate)!;
            var body = card["body"]!.AsArray();
            body[0]!["text"] = message;
            if (!saved)
            {
                body[1]!["value"] = text;
                body[2]!["value"] = targetFile ?? string.Empty;
            }
            TemplateJson = card.ToJsonString();
        }
        catch (Exception ex)
        {
            Debug.WriteLine($"[CnxCmdPal] Failed to rebuild capture card template: {ex.Message}");
            TemplateJson = CaptureTemplate;
        }
        finally
        {
            Interlocked.Exchange(ref _inFlight, 0);
            RefreshPage();
        }
    }

    internal static string FormatCaptureError(CnxEnvelope<CnxCaptureOutcome> outcome)
    {
        if (string.Equals(outcome.ErrorCode, "public_vault_write_refused", StringComparison.OrdinalIgnoreCase))
        {
            return "Active vault is public. Enable the public-write toggle below and submit again.";
        }

        if (!string.IsNullOrWhiteSpace(outcome.Message))
        {
            return outcome.Message.Trim();
        }

        return string.IsNullOrWhiteSpace(outcome.ErrorCode)
            ? "CogNexus capture failed."
            : $"CogNexus capture failed ({outcome.ErrorCode}).";
    }

    internal static bool TryParseFormInputs(
        string? inputsJson,
        out string text,
        out string? targetFile,
        out bool allowPublicWrite)
    {
        text = string.Empty;
        targetFile = null;
        allowPublicWrite = false;

        if (string.IsNullOrWhiteSpace(inputsJson))
        {
            return false;
        }

        try
        {
            using var doc = JsonDocument.Parse(inputsJson);
            var root = doc.RootElement;
            if (root.ValueKind != JsonValueKind.Object)
            {
                return false;
            }

            if (root.TryGetProperty("captureText", out var textProp)
                && textProp.ValueKind == JsonValueKind.String)
            {
                text = textProp.GetString()?.Trim() ?? string.Empty;
            }

            if (string.IsNullOrEmpty(text))
            {
                return false;
            }

            if (root.TryGetProperty("targetFile", out var fileProp)
                && fileProp.ValueKind == JsonValueKind.String)
            {
                var candidate = fileProp.GetString()?.Trim();
                if (!string.IsNullOrEmpty(candidate))
                {
                    targetFile = candidate;
                }
            }

            if (root.TryGetProperty("allowPublicWrite", out var allowProp))
            {
                allowPublicWrite = allowProp.ValueKind switch
                {
                    JsonValueKind.True => true,
                    JsonValueKind.False => false,
                    JsonValueKind.String => string.Equals(
                        allowProp.GetString(),
                        "true",
                        StringComparison.OrdinalIgnoreCase),
                    _ => false,
                };
            }

            return true;
        }
        catch (JsonException)
        {
            return false;
        }
    }
}
