# frozen_string_literal: true

require "json"
require "minitest/autorun"
require "nokogiri"
require "jekyll_obsidian"

class JekyllObsidianConformanceTest < Minitest::Test
  def self.vectors(name)
    suite = JSON.parse(File.read(File.join(__dir__, "#{name}.json")))
    raise "Unsupported #{name} schema" unless suite.fetch("schema_version") == 1

    suite.fetch("cases")
  end

  vectors("ofm-autolink").each do |vector|
    define_method("test_#{vector.fetch('id')}") do
      source = vector.fetch("index_roots").fetch(0)
      prefix = source == "." ? "" : "#{source}/"
      entries = vector.fetch("files").filter_map do |path, body|
        next unless prefix.empty? || path.start_with?(prefix)

        JekyllObsidian::SnapshotEntry.new(path: path.delete_prefix(prefix), kind: :note,
          bytes: body, size: body.bytesize, media_type: "text/markdown")
      end
      config = JekyllObsidian::BuildConfig.new(source:, theme: "kb", syntax_profile: "ofm@1",
        title: "Conformance", lang: "en", url: "https://example.invalid", baseurl: "", environment: "production",
        content: { "publish_by_default" => ["."] }, workspace_corpus_only_globs: vector.fetch("corpus_only_globs"))
      request = JekyllObsidian::BuildRequest.new(config:, snapshot: JekyllObsidian::Snapshot.new(entries:),
        reference_time: Time.utc(2026, 1, 1))
      result = JekyllObsidian::VaultCompiler.compile(request)
      assert result.success?, result.diagnostics.map(&:message).join("\n")
      target = vector.fetch("target_file").delete_prefix(prefix)
      page = result.pages.find { |item| item.data.dig("website", "id") == target }
      refute_nil page, target
      html = Nokogiri::HTML5.fragment(page.content)

      # The public site renders virtual links while Rust proposes Markdown edits.
      expected = vector.fetch("ruby_public_expected")
      links = html.css('a[data-autolink="true"]').map { |link| [prefix + link["data-note-id"], link.text] }
      assert_equal expected.fetch("proposals").map { |p| p.values_at("target_id", "expected_slice") }, links
      next unless expected.key?("explicit_link_targets")

      explicit = html.css("a[data-note-id]:not([data-autolink])").map { |link| prefix + link["data-note-id"] }
      assert_equal expected.fetch("explicit_link_targets").values.compact.sort, explicit.sort
      expected.fetch("explicit_link_targets").each do |label, id|
        assert_includes html.css(".website-unresolved").map(&:text), label unless id
      end
    end
  end

  vectors("graph-budget").each do |vector|
    define_method("test_#{vector.fetch('id')}") do
      budget = vector.fetch("budget")
      graph = JekyllObsidian::GraphBudget.prune(nodes: vector.fetch("nodes"), edges: vector.fetch("edges"),
        **budget.transform_keys(&:to_sym))
      expected = vector.fetch("assertions")
      %w[status total_nodes total_edges].each { |key| assert_equal expected.fetch(key), graph.fetch(key), key }
      ids = graph.fetch("nodes").map { |node| node.fetch("id") }
      edges = graph.fetch("edges")
      assert_empty expected.fetch("must_include_nodes") - ids
      assert_operator ids.length, :<=, expected.fetch("max_node_count", budget.fetch("max_nodes"))
      assert_operator edges.length, :<=, expected.fetch("max_edge_count", budget.fetch("max_edges"))
      assert_operator edges.length, :>=, expected.fetch("min_edge_count", 0)
      unless graph.fetch("status") == "stats_only"
        assert_operator JSON.generate(graph).bytesize, :<=, expected.fetch("max_serialized_bytes", budget.fetch("max_bytes"))
      end
      next unless expected.fetch("must_be_connected")

      neighbors = ids.to_h { |id| [id, []] }
      edges.each do |edge|
        from, to = edge.values_at("source", "target")
        neighbors.fetch(from) << to
        neighbors.fetch(to) << from
      end
      pending = [ids.fetch(0)]
      until pending.empty?
        adjacent = neighbors.delete(pending.pop)
        pending.concat(adjacent) if adjacent
      end
      assert_empty neighbors.keys, "Disconnected notes"
    end
  end
end
