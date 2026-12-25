-- Meeting memory: questions across meetings and the pre-meeting brief.
--
-- 1. Full-text search over each meeting's summary. Imported Teams recaps have
--    a summary but often no transcript, so transcript search alone misses
--    them. The summary lives inside summary_processes.result as JSON
--    (`markdown`), so this is a standalone FTS table kept in step by
--    triggers. Results that are not valid JSON, or carry no markdown, are
--    simply not indexed. The CASE guard is lazy, so a row that is not JSON never
--    reaches json_type and cannot fail the write.
CREATE VIRTUAL TABLE summaries_fts USING fts5(
    meeting_id UNINDEXED,
    markdown,
    tokenize='unicode61 remove_diacritics 2'
);

CREATE TRIGGER summaries_fts_ai AFTER INSERT ON summary_processes BEGIN
    INSERT INTO summaries_fts(meeting_id, markdown)
    SELECT new.meeting_id, json_extract(new.result, '$.markdown')
    WHERE CASE WHEN json_valid(new.result) THEN json_type(new.result, '$.markdown') = 'text' ELSE 0 END;
END;

CREATE TRIGGER summaries_fts_au AFTER UPDATE OF result ON summary_processes BEGIN
    DELETE FROM summaries_fts WHERE meeting_id = old.meeting_id;
    INSERT INTO summaries_fts(meeting_id, markdown)
    SELECT new.meeting_id, json_extract(new.result, '$.markdown')
    WHERE CASE WHEN json_valid(new.result) THEN json_type(new.result, '$.markdown') = 'text' ELSE 0 END;
END;

CREATE TRIGGER summaries_fts_ad AFTER DELETE ON summary_processes BEGIN
    DELETE FROM summaries_fts WHERE meeting_id = old.meeting_id;
END;

INSERT INTO summaries_fts(meeting_id, markdown)
SELECT meeting_id, json_extract(result, '$.markdown')
FROM summary_processes
WHERE CASE WHEN json_valid(result) THEN json_type(result, '$.markdown') = 'text' ELSE 0 END;

-- 2. Which action items the user ticked off. Items are read from the
--    summary each time, so this holds only the user's mark, keyed by a hash
--    of the item's normalised text: editing the summary keeps the mark of an
--    item whose text did not change.
CREATE TABLE IF NOT EXISTS action_item_states (
    meeting_id TEXT NOT NULL,
    item_key   TEXT NOT NULL,
    done       INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (meeting_id, item_key)
);

CREATE TRIGGER action_item_states_meeting_ad AFTER DELETE ON meetings BEGIN
    DELETE FROM action_item_states WHERE meeting_id = old.id;
END;
