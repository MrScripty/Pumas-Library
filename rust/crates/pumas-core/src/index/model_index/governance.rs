use super::*;

/// A model-type rule table and the name its rebuild renames it to.
struct RuleTable {
    live: &'static str,
    legacy: &'static str,
    create_sql: &'static str,
    columns: &'static str,
}

const ARCH_RULES_TABLE: RuleTable = RuleTable {
    live: "model_type_arch_rules",
    legacy: "model_type_arch_rules_legacy",
    create_sql: "CREATE TABLE model_type_arch_rules (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              pattern TEXT NOT NULL,
              match_style TEXT NOT NULL CHECK (match_style IN ('exact', 'prefix', 'suffix', 'wildcard')),
              model_type TEXT NOT NULL CHECK (model_type IN ('llm', 'vlm', 'reranker', 'decision', 'diffusion', 'video', 'audio', 'vision', 'embedding', 'unknown')),
              priority INTEGER NOT NULL DEFAULT 100,
              status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'pending', 'deprecated')),
              source TEXT NOT NULL DEFAULT 'system',
              notes TEXT,
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
              updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
            )",
    columns: "id, pattern, match_style, model_type, priority, status, source, notes, \
              created_at, updated_at",
};

const CONFIG_RULES_TABLE: RuleTable = RuleTable {
    live: "model_type_config_rules",
    legacy: "model_type_config_rules_legacy",
    create_sql: "CREATE TABLE model_type_config_rules (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              config_model_type TEXT NOT NULL,
              model_type TEXT NOT NULL CHECK (model_type IN ('llm', 'vlm', 'reranker', 'decision', 'diffusion', 'video', 'audio', 'vision', 'embedding', 'unknown')),
              priority INTEGER NOT NULL DEFAULT 100,
              status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'pending', 'deprecated')),
              source TEXT NOT NULL DEFAULT 'system',
              notes TEXT,
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
              updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
            )",
    columns: "id, config_model_type, model_type, priority, status, source, notes, \
              created_at, updated_at",
};

impl ModelIndex {
    /// Create metadata v2/additional governance tables.
    pub(super) fn ensure_metadata_v2_schema(
        conn: &Connection,
        identity: IndexSchemaIdentity,
    ) -> Result<()> {
        Self::migrate_model_type_rule_constraints(conn, identity)?;

        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS task_signature_mappings (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              signature_key TEXT NOT NULL,
              mapping_version INTEGER NOT NULL,
              input_modalities_json TEXT NOT NULL,
              output_modalities_json TEXT NOT NULL,
              task_type_primary TEXT NOT NULL,
              priority INTEGER NOT NULL DEFAULT 100,
              status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'pending', 'deprecated')),
              source TEXT NOT NULL DEFAULT 'system',
              supersedes_id INTEGER,
              change_reason TEXT,
              notes TEXT,
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
              updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
              FOREIGN KEY (supersedes_id) REFERENCES task_signature_mappings(id),
              UNIQUE(signature_key, mapping_version)
            );

            CREATE INDEX IF NOT EXISTS idx_task_signature_mappings_lookup
              ON task_signature_mappings(status, signature_key, priority, mapping_version DESC);

            CREATE UNIQUE INDEX IF NOT EXISTS idx_task_signature_mappings_one_active
              ON task_signature_mappings(signature_key)
              WHERE status = 'active';

            CREATE UNIQUE INDEX IF NOT EXISTS idx_task_signature_mappings_one_pending
              ON task_signature_mappings(signature_key)
              WHERE status = 'pending';

            CREATE TABLE IF NOT EXISTS model_type_arch_rules (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              pattern TEXT NOT NULL,
              match_style TEXT NOT NULL CHECK (match_style IN ('exact', 'prefix', 'suffix', 'wildcard')),
              model_type TEXT NOT NULL CHECK (model_type IN ('llm', 'vlm', 'reranker', 'decision', 'diffusion', 'video', 'audio', 'vision', 'embedding', 'unknown')),
              priority INTEGER NOT NULL DEFAULT 100,
              status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'pending', 'deprecated')),
              source TEXT NOT NULL DEFAULT 'system',
              notes TEXT,
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
              updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
            );

            CREATE UNIQUE INDEX IF NOT EXISTS idx_model_type_arch_rules_active_unique
              ON model_type_arch_rules(pattern, match_style)
              WHERE status = 'active';

            CREATE INDEX IF NOT EXISTS idx_model_type_arch_rules_lookup
              ON model_type_arch_rules(status, priority, pattern, match_style);

            CREATE TABLE IF NOT EXISTS model_type_config_rules (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              config_model_type TEXT NOT NULL,
              model_type TEXT NOT NULL CHECK (model_type IN ('llm', 'vlm', 'reranker', 'decision', 'diffusion', 'video', 'audio', 'vision', 'embedding', 'unknown')),
              priority INTEGER NOT NULL DEFAULT 100,
              status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'pending', 'deprecated')),
              source TEXT NOT NULL DEFAULT 'system',
              notes TEXT,
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
              updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
            );

            CREATE UNIQUE INDEX IF NOT EXISTS idx_model_type_config_rules_active_unique
              ON model_type_config_rules(config_model_type)
              WHERE status = 'active';

            CREATE INDEX IF NOT EXISTS idx_model_type_config_rules_lookup
              ON model_type_config_rules(status, priority, config_model_type);

            CREATE TABLE IF NOT EXISTS model_metadata_baselines (
              model_id TEXT PRIMARY KEY,
              schema_version INTEGER NOT NULL,
              baseline_json TEXT NOT NULL CHECK (json_valid(baseline_json)),
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
              created_by TEXT NOT NULL DEFAULT 'pumas-library',
              FOREIGN KEY (model_id) REFERENCES models(id) ON DELETE CASCADE
            );

            CREATE TRIGGER IF NOT EXISTS trg_model_metadata_baselines_no_update
            BEFORE UPDATE ON model_metadata_baselines
            FOR EACH ROW
            BEGIN
              SELECT RAISE(ABORT, 'model_metadata_baselines is immutable');
            END;

            CREATE TABLE IF NOT EXISTS model_metadata_overlays (
              overlay_id TEXT PRIMARY KEY,
              model_id TEXT NOT NULL,
              overlay_json TEXT NOT NULL CHECK (json_valid(overlay_json)),
              status TEXT NOT NULL DEFAULT 'active'
                CHECK (status IN ('active', 'superseded', 'reverted')),
              reason TEXT,
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
              created_by TEXT NOT NULL,
              FOREIGN KEY (model_id) REFERENCES models(id) ON DELETE CASCADE
            );

            CREATE INDEX IF NOT EXISTS idx_model_metadata_overlays_model
              ON model_metadata_overlays(model_id, created_at);

            CREATE UNIQUE INDEX IF NOT EXISTS idx_model_metadata_overlays_one_active
              ON model_metadata_overlays(model_id)
              WHERE status = 'active';

            CREATE TABLE IF NOT EXISTS model_metadata_history (
              event_id INTEGER PRIMARY KEY AUTOINCREMENT,
              model_id TEXT NOT NULL,
              overlay_id TEXT,
              actor TEXT NOT NULL,
              action TEXT NOT NULL
                CHECK (action IN (
                  'baseline_created',
                  'overlay_created',
                  'overlay_superseded',
                  'overlay_reverted',
                  'reset_to_original',
                  'field_updated'
                )),
              field_path TEXT,
              old_value_json TEXT,
              new_value_json TEXT,
              reason TEXT,
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
              FOREIGN KEY (model_id) REFERENCES models(id) ON DELETE CASCADE,
              FOREIGN KEY (overlay_id) REFERENCES model_metadata_overlays(overlay_id) ON DELETE SET NULL
            );

            CREATE INDEX IF NOT EXISTS idx_model_metadata_history_model
              ON model_metadata_history(model_id, created_at);

            CREATE TABLE IF NOT EXISTS dependency_profiles (
              profile_id TEXT NOT NULL,
              profile_version INTEGER NOT NULL,
              profile_hash TEXT,
              environment_kind TEXT NOT NULL,
              spec_json TEXT NOT NULL CHECK (json_valid(spec_json)),
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
              PRIMARY KEY (profile_id, profile_version)
            );

            CREATE INDEX IF NOT EXISTS idx_dependency_profiles_hash
              ON dependency_profiles(profile_hash);

            CREATE TABLE IF NOT EXISTS model_dependency_bindings (
              binding_id TEXT PRIMARY KEY,
              model_id TEXT NOT NULL,
              profile_id TEXT NOT NULL,
              profile_version INTEGER NOT NULL,
              binding_kind TEXT NOT NULL,
              backend_key TEXT,
              platform_selector TEXT,
              status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'deprecated')),
              priority INTEGER NOT NULL DEFAULT 100,
              attached_by TEXT,
              attached_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
              FOREIGN KEY (model_id) REFERENCES models(id) ON DELETE CASCADE,
              FOREIGN KEY (profile_id, profile_version) REFERENCES dependency_profiles(profile_id, profile_version)
            );

            CREATE INDEX IF NOT EXISTS idx_model_dependency_bindings_model
              ON model_dependency_bindings(model_id, status, binding_kind, backend_key, priority, binding_id);

            CREATE TABLE IF NOT EXISTS dependency_binding_history (
              event_id INTEGER PRIMARY KEY AUTOINCREMENT,
              binding_id TEXT NOT NULL,
              model_id TEXT NOT NULL,
              actor TEXT NOT NULL,
              action TEXT NOT NULL,
              old_value_json TEXT,
              new_value_json TEXT,
              reason TEXT,
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
              FOREIGN KEY (binding_id) REFERENCES model_dependency_bindings(binding_id) ON DELETE CASCADE,
              FOREIGN KEY (model_id) REFERENCES models(id) ON DELETE CASCADE
            );
            ",
        )?;

        Ok(())
    }

    fn migrate_model_type_rule_constraints(
        conn: &Connection,
        identity: IndexSchemaIdentity,
    ) -> Result<()> {
        Self::recover_interrupted_rule_table_rebuilds(conn)?;

        // A stamped index already has the current rule constraints; the
        // shape sniffing below recognises libraries from before the stamp.
        let sniff_constraints = identity == IndexSchemaIdentity::Unstamped;
        let arch_sql: Option<String> = conn
            .query_row(
                "SELECT sql FROM sqlite_master
                 WHERE type = 'table' AND name = 'model_type_arch_rules'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if sniff_constraints
            && arch_sql.as_deref().is_some_and(|sql| {
                let sql = sql.to_lowercase();
                ["'reranker'", "'vlm'", "'decision'", "'video'"]
                    .iter()
                    .any(|category| !sql.contains(category))
            })
        {
            Self::rebuild_model_type_arch_rules_table(conn)?;
        }

        let config_sql: Option<String> = conn
            .query_row(
                "SELECT sql FROM sqlite_master
                 WHERE type = 'table' AND name = 'model_type_config_rules'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if sniff_constraints
            && config_sql.as_deref().is_some_and(|sql| {
                let sql = sql.to_lowercase();
                ["'reranker'", "'vlm'", "'decision'", "'video'"]
                    .iter()
                    .any(|category| !sql.contains(category))
            })
        {
            Self::rebuild_model_type_config_rules_table(conn)?;
        }

        if config_sql.is_some() {
            let stale_multimodal_hint_rules: i64 = conn.query_row(
                "SELECT COUNT(*)
                 FROM model_type_config_rules
                 WHERE status = 'active'
                   AND (
                     (lower(config_model_type) = 'image-to-text' AND lower(model_type) != 'vlm')
                     OR (lower(config_model_type) = 'image-text-to-text' AND lower(model_type) != 'vlm')
                     OR (lower(config_model_type) = 'visual-question-answering' AND lower(model_type) != 'vlm')
                     OR (lower(config_model_type) = 'document-question-answering' AND lower(model_type) != 'vlm')
                     OR (lower(config_model_type) = 'video-text-to-text' AND lower(model_type) != 'vlm')
                   )",
                [],
                |row| row.get(0),
            )?;
            if stale_multimodal_hint_rules > 0 {
                Self::repair_multimodal_hint_rule_rows(conn)?;
            }
        }

        Ok(())
    }

    /// Run a multi-statement schema change as one unit: an interrupted
    /// rebuild never leaves a renamed table behind with an empty replacement.
    fn all_or_nothing(conn: &Connection, name: &str, sql: &str) -> Result<()> {
        crate::index::savepoint::with_savepoint(conn, name, |conn| {
            conn.execute_batch(sql).map_err(Into::into)
        })
    }

    fn rebuild_model_type_arch_rules_table(conn: &Connection) -> Result<()> {
        Self::rebuild_rule_table(conn, &ARCH_RULES_TABLE)
    }

    fn rebuild_model_type_config_rules_table(conn: &Connection) -> Result<()> {
        Self::rebuild_rule_table(conn, &CONFIG_RULES_TABLE)
    }

    /// Replace a rule table with the current definition, keeping every row.
    fn rebuild_rule_table(conn: &Connection, table: &RuleTable) -> Result<()> {
        let RuleTable {
            live,
            legacy,
            create_sql,
            columns,
        } = table;
        Self::all_or_nothing(
            conn,
            &format!("rebuild_{live}"),
            &format!(
                "ALTER TABLE {live} RENAME TO {legacy};
                 {create_sql};
                 INSERT INTO {live} ({columns}) SELECT {columns} FROM {legacy};
                 DROP TABLE {legacy};"
            ),
        )
    }

    /// Settle a `*_legacy` rule table left by a rebuild that an earlier
    /// release ran without a transaction and that was interrupted.
    ///
    /// With the live table missing, the rename was the last step that ran:
    /// the copy is finished as one unit. With both tables present it is
    /// unknown which one holds the person's rules, so startup is refused
    /// with a reason naming the table rather than guessing.
    fn recover_interrupted_rule_table_rebuilds(conn: &Connection) -> Result<()> {
        for table in [&ARCH_RULES_TABLE, &CONFIG_RULES_TABLE] {
            let RuleTable {
                live,
                legacy,
                create_sql,
                columns,
            } = table;
            if !Self::table_exists(conn, legacy)? {
                continue;
            }
            if Self::table_exists(conn, live)? {
                return Err(PumasError::Database {
                    message: format!(
                        "model index table {legacy} was left by an interrupted rule-table \
                         rebuild and {live} also exists; startup is refused so the rules in \
                         {legacy} are not lost. Keep the rules you need in {live}, then drop \
                         {legacy} and reopen the library"
                    ),
                    source: None,
                });
            }
            Self::all_or_nothing(
                conn,
                &format!("recover_{live}"),
                &format!(
                    "{create_sql};
                     INSERT INTO {live} ({columns}) SELECT {columns} FROM {legacy};
                     DROP TABLE {legacy};"
                ),
            )
            .map_err(|error| PumasError::Database {
                message: format!(
                    "model index table {live} could not be restored from {legacy}, left by an \
                     interrupted rule-table rebuild: {error}"
                ),
                source: None,
            })?;
            tracing::warn!(
                table = live,
                "Restored model-type rules from an interrupted rule-table rebuild"
            );
        }
        Ok(())
    }

    pub(super) fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
        Ok(conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
                params![name],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    fn repair_multimodal_hint_rule_rows(conn: &Connection) -> Result<()> {
        conn.execute_batch(
            "
            UPDATE model_type_config_rules
            SET model_type = 'vlm',
                priority = 60,
                status = 'active',
                source = 'system'
            WHERE lower(config_model_type) IN (
              'image-to-text',
              'image-text-to-text',
              'visual-question-answering',
              'document-question-answering',
              'video-text-to-text'
            );

            INSERT OR IGNORE INTO model_type_config_rules (config_model_type, model_type, priority, status, source) VALUES
              ('image-to-text', 'vlm', 60, 'active', 'system'),
              ('image-text-to-text', 'vlm', 60, 'active', 'system'),
              ('visual-question-answering', 'vlm', 60, 'active', 'system'),
              ('document-question-answering', 'vlm', 60, 'active', 'system'),
              ('video-text-to-text', 'vlm', 60, 'active', 'system');
            ",
        )?;

        Ok(())
    }

    /// Seed idempotent baseline rows for mapping/rule tables.
    ///
    /// Runs at every open, so it names only the rows that are not there. An
    /// ignored insert would still use up a row number in the file each time.
    pub(super) fn seed_metadata_v2_rows(conn: &Connection) -> Result<()> {
        conn.execute_batch(
            "
            INSERT OR IGNORE INTO task_signature_mappings (signature_key, mapping_version, input_modalities_json, output_modalities_json, task_type_primary, priority, status, source)
            WITH seed (signature_key, mapping_version, input_modalities_json, output_modalities_json, task_type_primary, priority, status, source) AS (VALUES
              ('text->text', 1, '[\"text\"]', '[\"text\"]', 'text-generation', 100, 'active', 'system'),
              ('text->image', 1, '[\"text\"]', '[\"image\"]', 'text-to-image', 100, 'active', 'system'),
              ('image->image', 1, '[\"image\"]', '[\"image\"]', 'image-to-image', 100, 'active', 'system'),
              ('text+image->image', 1, '[\"text\",\"image\"]', '[\"image\"]', 'text-image-to-image', 100, 'active', 'system'),
              ('text->audio', 1, '[\"text\"]', '[\"audio\"]', 'text-to-audio', 100, 'active', 'system'),
              ('audio->audio', 1, '[\"audio\"]', '[\"audio\"]', 'audio-to-audio', 100, 'active', 'system'),
              ('audio->text', 1, '[\"audio\"]', '[\"text\"]', 'audio-to-text', 100, 'active', 'system'),
              ('text->embedding', 1, '[\"text\"]', '[\"embedding\"]', 'text-embedding', 100, 'active', 'system'),
              ('image->embedding', 1, '[\"image\"]', '[\"embedding\"]', 'image-embedding', 100, 'active', 'system'),
              ('audio->embedding', 1, '[\"audio\"]', '[\"embedding\"]', 'audio-embedding', 100, 'active', 'system'),
              ('image->text', 1, '[\"image\"]', '[\"text\"]', 'image-to-text', 100, 'active', 'system'),
              ('image->mask', 1, '[\"image\"]', '[\"mask\"]', 'image-segmentation', 100, 'active', 'system'),
              ('image->depth', 1, '[\"image\"]', '[\"depth\"]', 'depth-estimation', 100, 'active', 'system'),
              ('image->bbox', 1, '[\"image\"]', '[\"bbox\"]', 'object-detection', 100, 'active', 'system'),
              ('video->text', 1, '[\"video\"]', '[\"text\"]', 'video-to-text', 100, 'active', 'system'),
              ('text+document->text', 1, '[\"text\",\"document\"]', '[\"text\"]', 'text-ranking', 100, 'active', 'system'),
              ('text+image->text', 1, '[\"text\",\"image\"]', '[\"text\"]', 'visual-question-answering', 100, 'active', 'system'),
              ('text+video->text', 1, '[\"text\",\"video\"]', '[\"text\"]', 'video-question-answering', 100, 'active', 'system'),
              ('text->video', 1, '[\"text\"]', '[\"video\"]', 'text-to-video', 100, 'active', 'system'),
              ('image->video', 1, '[\"image\"]', '[\"video\"]', 'image-to-video', 100, 'active', 'system'),
              ('text+image->video', 1, '[\"text\",\"image\"]', '[\"video\"]', 'image-text-to-video', 100, 'active', 'system'),
              ('video->video', 1, '[\"video\"]', '[\"video\"]', 'video-to-video', 100, 'active', 'system'),
              ('text->decision', 1, '[\"text\"]', '[\"decision\"]', 'text-classification', 100, 'active', 'system'),
              ('text->3d', 1, '[\"text\"]', '[\"3d\"]', 'text-to-3d', 100, 'active', 'system'),
              ('image->3d', 1, '[\"image\"]', '[\"3d\"]', 'image-to-3d', 100, 'active', 'system')
            )
            SELECT * FROM seed WHERE NOT EXISTS (
              SELECT 1 FROM task_signature_mappings AS held WHERE held.signature_key = seed.signature_key
                AND (held.mapping_version = seed.mapping_version OR held.status = 'active')
            );

            INSERT OR IGNORE INTO model_type_arch_rules (pattern, match_style, model_type, priority, status, source)
            WITH seed (pattern, match_style, model_type, priority, status, source) AS (VALUES
              ('ForCausalLM', 'suffix', 'llm', 100, 'active', 'system'),
              ('ForMaskedLM', 'suffix', 'llm', 100, 'active', 'system'),
              ('ForConditionalGeneration', 'suffix', 'llm', 100, 'active', 'system'),
              ('ForSequenceClassification', 'suffix', 'decision', 100, 'active', 'system'),
              ('ForTokenClassification', 'suffix', 'llm', 100, 'active', 'system'),
              ('ForQuestionAnswering', 'suffix', 'llm', 100, 'active', 'system'),
              ('ForSpeechSeq2Seq', 'suffix', 'audio', 100, 'active', 'system'),
              ('ForASR', 'suffix', 'audio', 100, 'active', 'system'),
              ('ForAudioClassification', 'suffix', 'audio', 100, 'active', 'system'),
              ('Whisper', 'prefix', 'audio', 100, 'active', 'system'),
              ('Encodec', 'prefix', 'audio', 100, 'active', 'system'),
              ('MossTTSDelayModel', 'exact', 'audio', 100, 'active', 'system'),
              ('ForImageClassification', 'suffix', 'vision', 100, 'active', 'system'),
              ('ForObjectDetection', 'suffix', 'vision', 100, 'active', 'system'),
              ('ForSemanticSegmentation', 'suffix', 'vision', 100, 'active', 'system'),
              ('ForImageSegmentation', 'suffix', 'vision', 100, 'active', 'system'),
              ('CLIPVisionModel', 'prefix', 'vision', 100, 'active', 'system'),
              ('VisionEncoderDecoderModel', 'exact', 'vlm', 90, 'active', 'system'),
              ('Florence', 'prefix', 'vlm', 90, 'active', 'system'),
              ('PaliGemma', 'prefix', 'vlm', 90, 'active', 'system'),
              ('Idefics', 'prefix', 'vlm', 90, 'active', 'system'),
              ('BLIP', 'prefix', 'vlm', 90, 'active', 'system'),
              ('Llava', 'prefix', 'vlm', 90, 'active', 'system'),
              ('UNet2DConditionModel', 'exact', 'diffusion', 100, 'active', 'system'),
              ('UNet2DModel', 'exact', 'diffusion', 100, 'active', 'system'),
              ('AutoencoderKL', 'exact', 'diffusion', 100, 'active', 'system'),
              ('VQModel', 'exact', 'diffusion', 100, 'active', 'system'),
              ('StableDiffusion*Pipeline', 'wildcard', 'diffusion', 100, 'active', 'system'),
              ('DiffusionPipeline', 'exact', 'diffusion', 100, 'active', 'system')
            )
            SELECT * FROM seed WHERE NOT EXISTS (
              SELECT 1 FROM model_type_arch_rules AS held WHERE held.pattern = seed.pattern
                AND held.match_style = seed.match_style AND held.status = 'active'
            );

            INSERT OR IGNORE INTO model_type_config_rules (config_model_type, model_type, priority, status, source)
            WITH seed (config_model_type, model_type, priority, status, source) AS (VALUES
              ('llm', 'llm', 50, 'active', 'system'),
              ('vlm', 'vlm', 50, 'active', 'system'),
              ('reranker', 'reranker', 50, 'active', 'system'),
              ('decision', 'decision', 50, 'active', 'system'),
              ('diffusion', 'diffusion', 50, 'active', 'system'),
              ('video', 'video', 50, 'active', 'system'),
              ('embedding', 'embedding', 50, 'active', 'system'),
              ('audio', 'audio', 50, 'active', 'system'),
              ('vision', 'vision', 50, 'active', 'system'),
              ('unknown', 'unknown', 50, 'active', 'system'),
              ('text-generation', 'llm', 60, 'active', 'system'),
              ('text2text-generation', 'llm', 60, 'active', 'system'),
              ('question-answering', 'llm', 60, 'active', 'system'),
              ('token-classification', 'llm', 60, 'active', 'system'),
              ('text-classification', 'decision', 60, 'active', 'system'),
              ('zero-shot-classification', 'decision', 60, 'active', 'system'),
              ('fill-mask', 'llm', 60, 'active', 'system'),
              ('translation', 'llm', 60, 'active', 'system'),
              ('summarization', 'llm', 60, 'active', 'system'),
              ('conversational', 'llm', 60, 'active', 'system'),
              ('text-ranking', 'reranker', 60, 'active', 'system'),
              ('text-to-image', 'diffusion', 60, 'active', 'system'),
              ('image-to-image', 'diffusion', 60, 'active', 'system'),
              ('unconditional-image-generation', 'diffusion', 60, 'active', 'system'),
              ('image-inpainting', 'diffusion', 60, 'active', 'system'),
              ('text-to-video', 'video', 60, 'active', 'system'),
              ('image-to-video', 'video', 60, 'active', 'system'),
              ('video-to-video', 'video', 60, 'active', 'system'),
              ('image-text-to-video', 'video', 60, 'active', 'system'),
              ('video-classification', 'vision', 60, 'active', 'system'),
              ('image-text-to-text', 'vlm', 60, 'active', 'system'),
              ('mask-generation', 'vision', 60, 'active', 'system'),
              ('text-to-3d', 'diffusion', 60, 'active', 'system'),
              ('image-to-3d', 'diffusion', 60, 'active', 'system'),
              ('text-to-audio', 'audio', 60, 'active', 'system'),
              ('text-to-speech', 'audio', 60, 'active', 'system'),
              ('automatic-speech-recognition', 'audio', 60, 'active', 'system'),
              ('audio-classification', 'audio', 60, 'active', 'system'),
              ('audio-to-audio', 'audio', 60, 'active', 'system'),
              ('voice-activity-detection', 'audio', 60, 'active', 'system'),
              ('image-classification', 'vision', 60, 'active', 'system'),
              ('image-segmentation', 'vision', 60, 'active', 'system'),
              ('object-detection', 'vision', 60, 'active', 'system'),
              ('zero-shot-image-classification', 'vision', 60, 'active', 'system'),
              ('depth-estimation', 'vision', 60, 'active', 'system'),
              ('image-feature-extraction', 'vision', 60, 'active', 'system'),
              ('zero-shot-object-detection', 'vision', 60, 'active', 'system'),
              ('image-to-text', 'vlm', 60, 'active', 'system'),
              ('visual-question-answering', 'vlm', 60, 'active', 'system'),
              ('document-question-answering', 'vlm', 60, 'active', 'system'),
              ('video-text-to-text', 'vlm', 60, 'active', 'system'),
              ('feature-extraction', 'embedding', 60, 'active', 'system'),
              ('sentence-similarity', 'embedding', 60, 'active', 'system'),
              ('llama', 'llm', 100, 'active', 'system'),
              ('mistral', 'llm', 100, 'active', 'system'),
              ('mixtral', 'llm', 100, 'active', 'system'),
              ('gpt2', 'llm', 100, 'active', 'system'),
              ('gpt_neo', 'llm', 100, 'active', 'system'),
              ('gpt_neox', 'llm', 100, 'active', 'system'),
              ('gptj', 'llm', 100, 'active', 'system'),
              ('phi', 'llm', 100, 'active', 'system'),
              ('phi3', 'llm', 100, 'active', 'system'),
              ('qwen2', 'llm', 100, 'active', 'system'),
              ('qwen2_vl', 'vlm', 95, 'active', 'system'),
              ('qwen2_5_vl', 'vlm', 95, 'active', 'system'),
              ('qwen3', 'llm', 100, 'active', 'system'),
              ('qwen3_vl', 'vlm', 95, 'active', 'system'),
              ('qwen3_5_vl', 'vlm', 95, 'active', 'system'),
              ('florence2', 'vlm', 95, 'active', 'system'),
              ('paligemma', 'vlm', 95, 'active', 'system'),
              ('idefics', 'vlm', 95, 'active', 'system'),
              ('gemma', 'llm', 100, 'active', 'system'),
              ('gemma2', 'llm', 100, 'active', 'system'),
              ('gemma3', 'llm', 100, 'active', 'system'),
              ('gemma3n', 'vlm', 95, 'active', 'system'),
              ('deepseek_v2', 'llm', 100, 'active', 'system'),
              ('deepseek_v3', 'llm', 100, 'active', 'system'),
              ('falcon', 'llm', 100, 'active', 'system'),
              ('mpt', 'llm', 100, 'active', 'system'),
              ('bloom', 'llm', 100, 'active', 'system'),
              ('opt', 'llm', 100, 'active', 'system'),
              ('codegen', 'llm', 100, 'active', 'system'),
              ('starcoder2', 'llm', 100, 'active', 'system'),
              ('rwkv', 'llm', 100, 'active', 'system'),
              ('rwkv5', 'llm', 100, 'active', 'system'),
              ('rwkv6', 'llm', 100, 'active', 'system'),
              ('mamba', 'llm', 100, 'active', 'system'),
              ('mamba2', 'llm', 100, 'active', 'system'),
              ('jamba', 'llm', 100, 'active', 'system'),
              ('dbrx', 'llm', 100, 'active', 'system'),
              ('stablelm', 'llm', 100, 'active', 'system'),
              ('stable_diffusion', 'diffusion', 100, 'active', 'system'),
              ('sdxl', 'diffusion', 100, 'active', 'system'),
              ('kandinsky', 'diffusion', 100, 'active', 'system'),
              ('pixart', 'diffusion', 100, 'active', 'system'),
              ('whisper', 'audio', 100, 'active', 'system'),
              ('cohere_asr', 'audio', 100, 'active', 'system'),
              ('wav2vec2', 'audio', 100, 'active', 'system'),
              ('hubert', 'audio', 100, 'active', 'system'),
              ('wavlm', 'audio', 100, 'active', 'system'),
              ('seamless_m4t', 'audio', 100, 'active', 'system'),
              ('bark', 'audio', 100, 'active', 'system'),
              ('musicgen', 'audio', 100, 'active', 'system'),
              ('encodec', 'audio', 100, 'active', 'system'),
              ('speecht5', 'audio', 100, 'active', 'system'),
              ('mms', 'audio', 100, 'active', 'system'),
              ('moss_tts_delay', 'audio', 100, 'active', 'system'),
              ('vit', 'vision', 100, 'active', 'system'),
              ('swin', 'vision', 100, 'active', 'system'),
              ('convnext', 'vision', 100, 'active', 'system'),
              ('deit', 'vision', 100, 'active', 'system'),
              ('beit', 'vision', 100, 'active', 'system'),
              ('dinov2', 'vision', 100, 'active', 'system'),
              ('clip', 'vision', 100, 'active', 'system'),
              ('siglip', 'vision', 100, 'active', 'system'),
              ('blip', 'vlm', 95, 'active', 'system'),
              ('blip2', 'vlm', 95, 'active', 'system'),
              ('sentence-transformers', 'embedding', 100, 'active', 'system'),
              ('bge', 'embedding', 100, 'active', 'system'),
              ('e5', 'embedding', 100, 'active', 'system'),
              ('gte', 'embedding', 100, 'active', 'system'),
              ('jina-embeddings', 'embedding', 100, 'active', 'system')
            )
            SELECT * FROM seed WHERE NOT EXISTS (
              SELECT 1 FROM model_type_config_rules AS held WHERE held.config_model_type = seed.config_model_type
                AND held.status = 'active'
            );
            ",
        )?;

        conn.execute_batch(
            "
            INSERT OR IGNORE INTO model_metadata_baselines (model_id, schema_version, baseline_json, created_at, created_by)
            SELECT
              m.id,
              COALESCE(CAST(json_extract(m.metadata_json, '$.schema_version') AS INTEGER), 1),
              m.metadata_json,
              m.updated_at,
              'pumas-library'
            FROM models m;

            INSERT INTO model_metadata_history (
              model_id, overlay_id, actor, action, field_path, old_value_json, new_value_json, reason, created_at
            )
            SELECT
              b.model_id,
              NULL,
              'pumas-library',
              'baseline_created',
              NULL,
              NULL,
              b.baseline_json,
              'migration-backfill',
              b.created_at
            FROM model_metadata_baselines b
            WHERE NOT EXISTS (
              SELECT 1
              FROM model_metadata_history h
              WHERE h.model_id = b.model_id AND h.action = 'baseline_created'
            );
            ",
        )?;

        Self::repair_use_category_rule_rows(conn)?;

        Ok(())
    }

    /// Bring system rules seeded by earlier versions to the use categories.
    /// `INSERT OR IGNORE` never updates an existing row, so libraries created
    /// before `decision` and `video` keep classifying classifiers as LLMs and
    /// video generators as image diffusion. Only active system rows change;
    /// rules a person edited or added keep their values.
    fn repair_use_category_rule_rows(conn: &Connection) -> Result<()> {
        conn.execute_batch(
            "
            UPDATE model_type_config_rules
            SET model_type = 'decision', updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
            WHERE source = 'system' AND status = 'active'
              AND lower(config_model_type) IN ('text-classification', 'zero-shot-classification')
              AND model_type != 'decision';

            UPDATE model_type_config_rules
            SET model_type = 'video', updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
            WHERE source = 'system' AND status = 'active'
              AND lower(config_model_type) IN
                ('text-to-video', 'image-to-video', 'video-to-video', 'image-text-to-video')
              AND model_type != 'video';

            UPDATE model_type_arch_rules
            SET model_type = 'decision', updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
            WHERE source = 'system' AND status = 'active'
              AND pattern = 'ForSequenceClassification' AND match_style = 'suffix'
              AND model_type != 'decision';
            ",
        )?;
        Ok(())
    }

    /// Set whether a model is excluded from linking for a given app.
    pub fn set_link_exclusion(&self, model_id: &str, app_id: &str, excluded: bool) -> Result<()> {
        let conn = self.conn.lock().map_err(|_| PumasError::Database {
            message: "Failed to acquire connection lock".to_string(),
            source: None,
        })?;

        if excluded {
            let now = chrono::Utc::now().to_rfc3339();
            conn.execute(
                "INSERT OR IGNORE INTO model_link_exclusions (model_id, app_id, excluded_at)
                 VALUES (?1, ?2, ?3)",
                params![model_id, app_id, now],
            )?;
        } else {
            conn.execute(
                "DELETE FROM model_link_exclusions WHERE model_id = ?1 AND app_id = ?2",
                params![model_id, app_id],
            )?;
        }

        Ok(())
    }

    /// Check if a model is excluded from linking for a given app.
    pub fn is_link_excluded(&self, model_id: &str, app_id: &str) -> Result<bool> {
        let conn = self.conn.lock().map_err(|_| PumasError::Database {
            message: "Failed to acquire connection lock".to_string(),
            source: None,
        })?;

        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM model_link_exclusions WHERE model_id = ?1 AND app_id = ?2",
            params![model_id, app_id],
            |row| row.get(0),
        )?;

        Ok(count > 0)
    }

    /// Get all excluded model IDs for a given app.
    pub fn get_excluded_model_ids(&self, app_id: &str) -> Result<Vec<String>> {
        let conn = self.conn.lock().map_err(|_| PumasError::Database {
            message: "Failed to acquire connection lock".to_string(),
            source: None,
        })?;

        let mut stmt =
            conn.prepare("SELECT model_id FROM model_link_exclusions WHERE app_id = ?1")?;
        let rows = stmt.query_map(params![app_id], |row| row.get(0))?;

        let mut ids = Vec::new();
        for row in rows {
            ids.push(row?);
        }

        Ok(ids)
    }

    /// Count link exclusion rows for a model across all apps.
    pub fn count_model_link_exclusions(&self, model_id: &str) -> Result<usize> {
        let conn = self.conn.lock().map_err(|_| PumasError::Database {
            message: "Failed to acquire connection lock".to_string(),
            source: None,
        })?;

        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM model_link_exclusions WHERE model_id = ?1",
            params![model_id],
            |row| row.get(0),
        )?;

        Ok(count as usize)
    }

    /// Resolve an active task-signature mapping row.
    pub fn get_active_task_signature_mapping(
        &self,
        signature_key: &str,
    ) -> Result<Option<TaskSignatureMapping>> {
        let conn = self.conn.lock().map_err(|_| PumasError::Database {
            message: "Failed to acquire connection lock".to_string(),
            source: None,
        })?;

        let row = conn
            .query_row(
                "SELECT
                    id,
                    signature_key,
                    mapping_version,
                    input_modalities_json,
                    output_modalities_json,
                    task_type_primary,
                    priority,
                    status,
                    source
                 FROM task_signature_mappings
                 WHERE status = 'active' AND signature_key = ?1
                 ORDER BY priority ASC, mapping_version DESC
                 LIMIT 1",
                params![signature_key],
                |row| {
                    let input_json: String = row.get(3)?;
                    let output_json: String = row.get(4)?;
                    Ok(TaskSignatureMapping {
                        id: row.get(0)?,
                        signature_key: row.get(1)?,
                        mapping_version: row.get(2)?,
                        input_modalities: serde_json::from_str(&input_json).unwrap_or_default(),
                        output_modalities: serde_json::from_str(&output_json).unwrap_or_default(),
                        task_type_primary: row.get(5)?,
                        priority: row.get(6)?,
                        status: row.get(7)?,
                        source: row.get(8)?,
                    })
                },
            )
            .optional()?;

        Ok(row)
    }

    /// Upsert the per-signature pending mapping row used for runtime discovery.
    pub fn upsert_pending_task_signature_mapping(
        &self,
        signature_key: &str,
        input_modalities: &[String],
        output_modalities: &[String],
    ) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|_| PumasError::Database {
            message: "Failed to acquire connection lock".to_string(),
            source: None,
        })?;

        let tx = conn.transaction()?;

        let existing_pending_id: Option<i64> = tx
            .query_row(
                "SELECT id
                 FROM task_signature_mappings
                 WHERE signature_key = ?1 AND status = 'pending'
                 LIMIT 1",
                params![signature_key],
                |row| row.get(0),
            )
            .optional()?;

        if let Some(pending_id) = existing_pending_id {
            tx.execute(
                "UPDATE task_signature_mappings
                 SET
                   input_modalities_json = ?1,
                   output_modalities_json = ?2,
                   updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                 WHERE id = ?3",
                params![
                    serde_json::to_string(input_modalities)?,
                    serde_json::to_string(output_modalities)?,
                    pending_id
                ],
            )?;
        } else {
            let next_version: i64 = tx.query_row(
                "SELECT COALESCE(MAX(mapping_version), 0) + 1
                 FROM task_signature_mappings
                 WHERE signature_key = ?1",
                params![signature_key],
                |row| row.get(0),
            )?;

            tx.execute(
                "INSERT INTO task_signature_mappings (
                   signature_key,
                   mapping_version,
                   input_modalities_json,
                   output_modalities_json,
                   task_type_primary,
                   priority,
                   status,
                   source,
                   notes
                 ) VALUES (?1, ?2, ?3, ?4, 'unknown', 100, 'pending', 'runtime-discovered', 'auto-staged unknown signature')",
                params![
                    signature_key,
                    next_version,
                    serde_json::to_string(input_modalities)?,
                    serde_json::to_string(output_modalities)?,
                ],
            )?;
        }

        tx.commit()?;
        Ok(())
    }

    /// List active architecture/class model-type resolver rules.
    pub fn list_active_model_type_arch_rules(&self) -> Result<Vec<ModelTypeArchRule>> {
        let conn = self.conn.lock().map_err(|_| PumasError::Database {
            message: "Failed to acquire connection lock".to_string(),
            source: None,
        })?;

        let mut stmt = conn.prepare(
            "SELECT pattern, match_style, model_type, priority
             FROM model_type_arch_rules
             WHERE status = 'active'
             ORDER BY priority ASC, pattern ASC, match_style ASC",
        )?;

        let rows = stmt.query_map([], |row| {
            Ok(ModelTypeArchRule {
                pattern: row.get(0)?,
                match_style: row.get(1)?,
                model_type: row.get(2)?,
                priority: row.get(3)?,
            })
        })?;

        let mut rules = Vec::new();
        for row in rows {
            rules.push(row?);
        }
        Ok(rules)
    }

    /// List active config.model_type resolver rules.
    pub fn list_active_model_type_config_rules(&self) -> Result<Vec<ModelTypeConfigRule>> {
        let conn = self.conn.lock().map_err(|_| PumasError::Database {
            message: "Failed to acquire connection lock".to_string(),
            source: None,
        })?;

        let mut stmt = conn.prepare(
            "SELECT config_model_type, model_type, priority
             FROM model_type_config_rules
             WHERE status = 'active'
             ORDER BY priority ASC, config_model_type ASC",
        )?;

        let rows = stmt.query_map([], |row| {
            Ok(ModelTypeConfigRule {
                config_model_type: row.get(0)?,
                model_type: row.get(1)?,
                priority: row.get(2)?,
            })
        })?;

        let mut rules = Vec::new();
        for row in rows {
            rules.push(row?);
        }
        Ok(rules)
    }

    /// Translate a raw model-type hint (HF pipeline tag, config model_type, or canonical type)
    /// to a canonical Pumas model type using active SQLite config rules.
    pub fn resolve_model_type_hint(&self, raw_hint: &str) -> Result<Option<String>> {
        let hint = raw_hint.trim().to_lowercase();
        if hint.is_empty() {
            return Ok(None);
        }

        let conn = self.conn.lock().map_err(|_| PumasError::Database {
            message: "Failed to acquire connection lock".to_string(),
            source: None,
        })?;

        let mut stmt = conn.prepare(
            "SELECT model_type
             FROM model_type_config_rules
             WHERE status = 'active'
               AND lower(config_model_type) = ?1
             ORDER BY priority ASC
             LIMIT 1",
        )?;

        let mapped: Option<String> = stmt.query_row(params![hint], |row| row.get(0)).optional()?;

        Ok(mapped)
    }
}

#[cfg(test)]
mod rebuild_tests {
    use super::*;

    #[test]
    fn a_failed_rule_table_rebuild_leaves_the_original_table_and_rows() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE model_type_arch_rules (id INTEGER PRIMARY KEY, pattern TEXT);
             INSERT INTO model_type_arch_rules (pattern) VALUES ('UserRuleForASR');",
        )
        .unwrap();

        // Fails after the rename, as an interrupted rebuild would.
        let result = ModelIndex::all_or_nothing(
            &conn,
            "rebuild_model_type_arch_rules",
            "ALTER TABLE model_type_arch_rules RENAME TO model_type_arch_rules_legacy;
             CREATE TABLE model_type_arch_rules (id INTEGER PRIMARY KEY, pattern TEXT);
             INSERT INTO model_type_arch_rules SELECT * FROM missing_table;",
        );

        assert!(result.is_err());
        let pattern: String = conn
            .query_row("SELECT pattern FROM model_type_arch_rules", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(pattern, "UserRuleForASR");
        let legacy: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'model_type_arch_rules_legacy'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(legacy, 0);
        // The connection is usable afterwards: no savepoint is left open.
        assert!(conn.is_autocommit());
    }

    /// Open an index, add a person's rule, and close it again.
    fn library_with_user_rule(temp: &tempfile::TempDir) -> std::path::PathBuf {
        let path = temp.path().join("models.db");
        drop(ModelIndex::new(&path).unwrap());
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "INSERT INTO model_type_arch_rules (pattern, match_style, model_type, source)
                 VALUES ('UserRuleForASR', 'suffix', 'audio', 'user');",
            )
            .unwrap();
        path
    }

    fn user_rule_count(conn: &Connection, table: &str) -> i64 {
        conn.query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE pattern = 'UserRuleForASR'"),
            [],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[test]
    fn a_rebuild_interrupted_after_the_rename_is_completed_on_open() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = library_with_user_rule(&temp);
        // The state a crash right after the rename left behind.
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "ALTER TABLE model_type_arch_rules RENAME TO model_type_arch_rules_legacy;",
            )
            .unwrap();

        let index = ModelIndex::new(&path).unwrap();

        let rules = index.list_active_model_type_arch_rules().unwrap();
        assert!(rules.iter().any(|rule| rule.pattern == "UserRuleForASR"));
        let conn = index.conn.lock().unwrap();
        assert!(!ModelIndex::table_exists(&conn, "model_type_arch_rules_legacy").unwrap());
        assert_eq!(user_rule_count(&conn, "model_type_arch_rules"), 1);
        // The live table's indexes are back.
        let unique_index: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE name = 'idx_model_type_arch_rules_active_unique'
                   AND tbl_name = 'model_type_arch_rules'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(unique_index, 1);
    }

    #[test]
    fn a_rebuild_interrupted_with_both_tables_present_refuses_to_open() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = library_with_user_rule(&temp);
        // The state a crash after the replacement table was created left
        // behind: the person's rules sit in the legacy table.
        Connection::open(&path)
            .unwrap()
            .execute_batch(&format!(
                "ALTER TABLE model_type_config_rules RENAME TO model_type_config_rules_legacy;
                 {};",
                CONFIG_RULES_TABLE.create_sql
            ))
            .unwrap();

        let error = match ModelIndex::new(&path) {
            Err(error) => error,
            Ok(_) => panic!("an ambiguous rule-table state must refuse to open"),
        };
        match &error {
            PumasError::Database { message, source } => {
                assert!(source.is_none());
                assert!(
                    message.contains("model_type_config_rules_legacy"),
                    "{message}"
                );
                assert!(message.contains("refused"), "{message}");
            }
            other => panic!("expected a typed refusal, got {other:?}"),
        }

        // Nothing was changed: both tables and their rows are still there.
        let conn = Connection::open(&path).unwrap();
        assert!(ModelIndex::table_exists(&conn, "model_type_config_rules_legacy").unwrap());
        let legacy_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM model_type_config_rules_legacy",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(legacy_rows > 0);
        assert_eq!(user_rule_count(&conn, "model_type_arch_rules"), 1);
    }
}
