# Meeting Summary Templates

This directory contains template definitions for meeting summary generation.

## Available Templates

Every `*.json` file in this directory is bundled with the app and appears in the template picker; no code change is needed to add one. Keep the set small: each template covers one kind of meeting, and `standard_meeting` is the fallback for anything else.

| ID | Name | Use for |
| --- | --- | --- |
| `briefing_training` | Briefing & Training | One-to-many sessions: town halls, release presentations, trainings and knowledge transfers, and internal team meetings |
| `client_account` | Client Account & Sales | Internal account-team reviews of one client (CET), executive engagement debriefs, and sales or pre-sales opportunity calls |
| `client_workshop` | Client Workshop | Client design and requirements workshops, kickoffs, scoping and estimation reviews, and reviews of workshop minutes or open points |
| `delivery_sync` | Delivery Sync | Project delivery calls: stream dailies, case and defect reviews, Delta release and go-live readiness, production issues and technical investigations |
| `people_staffing` | People & Staffing | 1:1s, staffing and pipeline reviews, year-end calibration and talent discussions, headcount and hiring |
| `standard_meeting` | Standard Meeting Notes | A standard template for general meetings, focusing on key outcomes and actions |

Retired IDs (`daily_standup`, `project_sync`, `sales_marketing_client_call`, `retrospective`, `psychatric_session`) still load: `defaults::replacement_for_retired_template` maps each to its replacement, unless a custom template with that ID exists.

Section instructions must not end with a period: the prompt builder appends one. `test_bundled_template_files_are_valid` checks this and validates every file.

## Template Structure

Each template JSON file follows this schema:

```json
{
  "name": "Template Name",
  "description": "Brief description of the template's purpose",
  "sections": [
    {
      "title": "Section Title",
      "instruction": "Instructions for the LLM on what to extract/include",
      "format": "paragraph|list|string",
      "item_format": "Optional: Markdown table format for list items"
    }
  ]
}
```

## Custom Templates

Users can add custom templates to the application data directory:

- **macOS**: `~/Library/Application Support/Meetily/templates/`
- **Windows**: `%APPDATA%\Meetily\templates\`
- **Linux**: `~/.local/share/Meetily/templates/`

Custom templates override built-in templates with the same filename.
