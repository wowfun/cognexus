using Microsoft.CommandPalette.Extensions;
using Microsoft.CommandPalette.Extensions.Toolkit;
using CnxCmdPal.Pages;

namespace CnxCmdPal;

public sealed partial class CnxCommandsProvider : CommandProvider
{
    private readonly CnxSearchPage _searchPage;
    private readonly ICommandItem[] _commands;

    public CnxCommandsProvider()
    {
        DisplayName = "CogNexus";
        Icon = new IconInfo("\uE736"); // Library / Reading glyph
        var cli = new CnxCliClient();

        _searchPage = new CnxSearchPage(cli);
        var capturePage = new CnxCapturePage(cli);

        _commands =
        [
            new CommandItem(_searchPage)
            {
                Title = "CogNexus: Lookup Concept & Concordance",
                Subtitle = "Search concepts, definitions, aliases, and paragraph concordance",
            },
            new CommandItem(capturePage)
            {
                Title = "CogNexus: Quick Capture",
                Subtitle = "Append a note or clipping directly to today's daily note",
            },
        ];
    }

    public override ICommandItem[] TopLevelCommands() => _commands;

    internal void Shutdown()
    {
        _searchPage.Dispose();
    }
}
