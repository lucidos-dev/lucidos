-- Defaults are the shipped definition. The existing columns remain effective values.
ALTER TABLE models ADD COLUMN settings_revision uuid NOT NULL DEFAULT gen_random_uuid();
ALTER TABLE models ADD COLUMN builtin_defaults jsonb;
ALTER TABLE models ADD COLUMN model_overrides jsonb NOT NULL DEFAULT '{}';

CREATE FUNCTION model_settings(m models) RETURNS jsonb LANGUAGE sql STABLE AS $$
    SELECT jsonb_build_object('label', m.label, 'routes', m.routes,
        'preferred_provider', m.preferred_provider, 'vision', m.vision,
        'sort_order', m.sort_order, 'default_effort', m.default_effort)
$$;

-- Preserve an explicit JSON null (provider default) separately from an absent key.
CREATE FUNCTION track_model_overrides() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    k text;
    settings jsonb := model_settings(NEW);
BEGIN
    IF NEW.builtin_defaults IS NOT NULL AND NEW.builtin_defaults IS NOT DISTINCT FROM OLD.builtin_defaults THEN
        FOR k IN SELECT jsonb_object_keys(settings) LOOP
            IF settings->k IS DISTINCT FROM model_settings(OLD)->k THEN
                NEW.model_overrides := NEW.model_overrides - k;
                IF settings->k IS DISTINCT FROM NEW.builtin_defaults->k THEN
                    NEW.model_overrides := NEW.model_overrides || jsonb_build_object(k, settings->k);
                END IF;
            END IF;
        END LOOP;
    END IF;
    IF NEW IS DISTINCT FROM OLD THEN
        NEW.settings_revision := gen_random_uuid();
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER model_settings_changed BEFORE UPDATE ON models
FOR EACH ROW EXECUTE FUNCTION track_model_overrides();

CREATE FUNCTION reconcile_model_defaults(definitions jsonb) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    definition jsonb;
    shipped models;
    previous models;
    effective models;
    overrides jsonb;
BEGIN
    FOR definition IN SELECT jsonb_array_elements(definitions) LOOP
        shipped := jsonb_populate_record(NULL::models, definition);
        SELECT * INTO previous FROM models WHERE id = shipped.id FOR UPDATE;
        IF NOT FOUND THEN
            IF shipped.successor IS NULL THEN
                INSERT INTO models(id,label,routes,vision,sort_order,source,default_effort,preferred_provider,builtin_defaults)
                VALUES(shipped.id,shipped.label,shipped.routes,shipped.vision,shipped.sort_order,
                       'builtin',shipped.default_effort,shipped.preferred_provider,definition);
            END IF;
            CONTINUE;
        END IF;

        overrides := previous.model_overrides;
        IF previous.source = 'user' OR previous.builtin_defaults IS NULL THEN
            SELECT coalesce(jsonb_object_agg(key,value),'{}') INTO overrides
            FROM jsonb_each(model_settings(previous))
            WHERE value IS DISTINCT FROM definition->key
               OR (previous.source = 'user' AND key IN ('routes','preferred_provider','default_effort'));
        END IF;
        -- A dropped preference would silently move calls to another provider.
        IF overrides->>'preferred_provider' IS NOT NULL AND NOT EXISTS (
            SELECT FROM jsonb_array_elements(shipped.routes) r
            WHERE r->>'provider' = overrides->>'preferred_provider'
        ) THEN
            overrides := overrides || jsonb_build_object('routes', previous.routes);
        END IF;
        effective := jsonb_populate_record(shipped, overrides);
        -- Never replay retire_model here. Its pin rewrites would redirect saved calls.
        UPDATE models SET source='builtin', builtin_defaults=definition, model_overrides=overrides,
            label=effective.label, sort_order=effective.sort_order, routes=effective.routes,
            preferred_provider=effective.preferred_provider, vision=effective.vision,
            default_effort=effective.default_effort
        WHERE id=shipped.id;
    END LOOP;
END $$;

-- Snapshot of the clean catalogue immediately before this migration.
SELECT reconcile_model_defaults($catalog$[
{"id":"claude-fable-5","label":"Fable 5","routes":[{"provider":"github-copilot","context_window":1000000},{"provider":"anthropic","context_window":1000000},{"provider":"claude-gateway","context_window":1000000}],"vision":true,"successor":"claude-fable-5-1","sort_order":0,"default_effort":"high","preferred_provider":null},
{"id":"claude-fable-5-1","label":"Fable 5.1","routes":[{"id":"claude-fable-5.1","provider":"github-copilot","context_window":1000000},{"provider":"anthropic","context_window":1000000},{"provider":"claude-gateway","context_window":1000000}],"vision":true,"successor":null,"sort_order":-2,"default_effort":"high","preferred_provider":null},
{"id":"claude-fable-5-1[1m]","label":"Fable 5.1 (1M)","routes":[{"provider":"anthropic","context_window":1000000},{"provider":"claude-gateway","context_window":1000000}],"vision":true,"successor":"claude-fable-5-1","sort_order":-1,"default_effort":"high","preferred_provider":null},
{"id":"claude-fable-5[1m]","label":"Fable 5 (1M)","routes":[{"provider":"anthropic","context_window":1000000},{"provider":"claude-gateway","context_window":1000000}],"vision":true,"successor":"claude-fable-5-1","sort_order":1,"default_effort":"high","preferred_provider":null},
{"id":"claude-fable-5-2","label":"Fable 5.2","routes":[{"id":"claude-fable-5.2","provider":"github-copilot","context_window":1000000},{"provider":"anthropic","context_window":1000000},{"provider":"claude-gateway","context_window":1000000}],"vision":true,"successor":null,"sort_order":-3,"default_effort":"high","preferred_provider":null},
{"id":"claude-haiku-4-5","label":"Haiku 4.5","routes":[{"id":"claude-haiku-4.5","provider":"github-copilot","context_window":200000},{"provider":"vertex","context_window":200000},{"provider":"anthropic","context_window":200000},{"provider":"claude-gateway","context_window":200000},{"id":"anthropic/claude-haiku-4.5","provider":"openrouter","context_window":200000}],"vision":true,"successor":"claude-haiku-5-5","sort_order":18,"default_effort":"none","preferred_provider":null},
{"id":"claude-haiku-5-5","label":"Haiku 5.5","routes":[{"id":"claude-haiku-5.5","provider":"github-copilot","context_window":1000000},{"provider":"vertex","context_window":1000000},{"provider":"anthropic","context_window":1000000},{"provider":"claude-gateway","context_window":1000000},{"id":"anthropic/claude-haiku-5.5","provider":"openrouter","context_window":1000000}],"vision":true,"successor":null,"sort_order":9,"default_effort":"medium","preferred_provider":null},
{"id":"claude-opus-4-5@20251101","label":"Opus 4.5","routes":[{"provider":"vertex"}],"vision":true,"successor":"claude-opus-5-5","sort_order":18,"default_effort":"none","preferred_provider":null},
{"id":"claude-opus-4-6","label":"Opus 4.6","routes":[{"provider":"vertex"}],"vision":true,"successor":"claude-opus-5-5","sort_order":14,"default_effort":"none","preferred_provider":null},
{"id":"claude-opus-4-6[1m]","label":"Opus 4.6 (1M)","routes":[{"provider":"vertex","context_window":1000000}],"vision":true,"successor":"claude-opus-5-5","sort_order":15,"default_effort":"none","preferred_provider":null},
{"id":"claude-opus-4-7","label":"Opus 4.7","routes":[{"provider":"vertex"}],"vision":true,"successor":"claude-opus-5-5","sort_order":12,"default_effort":"none","preferred_provider":null},
{"id":"claude-opus-4-7[1m]","label":"Opus 4.7 (1M)","routes":[{"provider":"vertex","context_window":1000000}],"vision":true,"successor":"claude-opus-5-5","sort_order":13,"default_effort":"none","preferred_provider":null},
{"id":"claude-opus-4-8","label":"Opus 4.8","routes":[{"id":"claude-opus-4.8","provider":"github-copilot"},{"provider":"vertex"}],"vision":true,"successor":"claude-opus-5-5","sort_order":10,"default_effort":"none","preferred_provider":null},
{"id":"claude-opus-4-8[1m]","label":"Opus 4.8 (1M)","routes":[{"provider":"vertex","context_window":1000000}],"vision":true,"successor":"claude-opus-5-5","sort_order":11,"default_effort":"none","preferred_provider":null},
{"id":"claude-opus-5","label":"Opus 5","routes":[{"provider":"vertex","context_window":1000000},{"provider":"anthropic","context_window":1000000},{"provider":"claude-gateway","context_window":1000000}],"vision":true,"successor":"claude-opus-5-5","sort_order":5,"default_effort":"high","preferred_provider":null},
{"id":"claude-opus-5[1m]","label":"Opus 5 (1M)","routes":[{"provider":"vertex","context_window":1000000},{"provider":"anthropic"},{"provider":"claude-gateway"}],"vision":true,"successor":"claude-opus-5-5","sort_order":6,"default_effort":"high","preferred_provider":null},
{"id":"claude-opus-5-5","label":"Opus 5.5","routes":[{"id":"claude-opus-5.5","provider":"github-copilot","context_window":1000000},{"provider":"vertex","context_window":1000000},{"provider":"anthropic","context_window":1000000},{"provider":"claude-gateway","context_window":1000000}],"vision":true,"successor":null,"sort_order":2,"default_effort":"medium","preferred_provider":null},
{"id":"claude-opus-5-5[1m]","label":"Opus 5.5 (1M)","routes":[{"provider":"vertex","context_window":1000000},{"provider":"anthropic"},{"provider":"claude-gateway"}],"vision":true,"successor":"claude-opus-5-5","sort_order":3,"default_effort":"medium","preferred_provider":null},
{"id":"claude-opus-5-6","label":"Opus 5.6","routes":[{"provider":"vertex","context_window":1000000},{"provider":"anthropic","context_window":1000000},{"provider":"claude-gateway","context_window":1000000},{"id":"anthropic/claude-opus-5.6","provider":"openrouter","context_window":1000000}],"vision":true,"successor":null,"sort_order":1,"default_effort":"medium","preferred_provider":null},
{"id":"claude-sonnet-4-6","label":"Sonnet 4.6","routes":[{"id":"claude-sonnet-4.6","provider":"github-copilot"},{"provider":"vertex"}],"vision":true,"successor":"claude-sonnet-5-5","sort_order":16,"default_effort":"none","preferred_provider":null},
{"id":"claude-sonnet-4-6[1m]","label":"Sonnet 4.6 (1M)","routes":[{"provider":"vertex","context_window":1000000}],"vision":true,"successor":"claude-sonnet-5-5","sort_order":17,"default_effort":"none","preferred_provider":null},
{"id":"claude-sonnet-5","label":"Sonnet 5","routes":[{"provider":"github-copilot"},{"provider":"vertex"},{"provider":"anthropic"},{"provider":"claude-gateway"}],"vision":true,"successor":"claude-sonnet-5-5","sort_order":7,"default_effort":"high","preferred_provider":null},
{"id":"claude-sonnet-5[1m]","label":"Sonnet 5 (1M)","routes":[{"provider":"vertex","context_window":1000000},{"provider":"anthropic"},{"provider":"claude-gateway"}],"vision":true,"successor":"claude-sonnet-5-5","sort_order":8,"default_effort":"high","preferred_provider":null},
{"id":"claude-sonnet-5-5","label":"Sonnet 5.5","routes":[{"id":"claude-sonnet-5.5","provider":"github-copilot","context_window":1000000},{"provider":"vertex","context_window":1000000},{"provider":"anthropic","context_window":1000000},{"provider":"claude-gateway","context_window":1000000}],"vision":true,"successor":null,"sort_order":4,"default_effort":"high","preferred_provider":null},
{"id":"claude-sonnet-5-5[1m]","label":"Sonnet 5.5 (1M)","routes":[{"provider":"vertex","context_window":1000000},{"provider":"anthropic","context_window":1000000},{"provider":"claude-gateway","context_window":1000000}],"vision":true,"successor":"claude-sonnet-5-5","sort_order":4,"default_effort":"high","preferred_provider":null},
{"id":"claude-sonnet-5-6","label":"Sonnet 5.6","routes":[{"provider":"vertex","context_window":1000000},{"provider":"anthropic","context_window":1000000},{"provider":"claude-gateway","context_window":1000000},{"id":"anthropic/claude-sonnet-5.6","provider":"openrouter","context_window":1000000}],"vision":true,"successor":null,"sort_order":3,"default_effort":"medium","preferred_provider":null},
{"id":"gemini-3.1-flash-lite","label":"Gemini 3.1 Flash-Lite","routes":[{"provider":"vertex","context_window":1048576},{"id":"google/gemini-3.1-flash-lite","provider":"openrouter","context_window":1048576}],"vision":true,"successor":"gemini-4-hydrogen","sort_order":33,"default_effort":"low","preferred_provider":null},
{"id":"gemini-3.1-pro-preview","label":"Gemini 3.1 Pro","routes":[{"provider":"vertex","context_window":1048576}],"vision":true,"successor":"gemini-4-neon","sort_order":30,"default_effort":"high","preferred_provider":null},
{"id":"gemini-3.5-flash","label":"Gemini 3.5 Flash","routes":[{"provider":"vertex","context_window":1048576}],"vision":true,"successor":"gemini-4-hydrogen","sort_order":31,"default_effort":"medium","preferred_provider":null},
{"id":"gemini-3.8-flash","label":"Gemini 3.8 Flash","routes":[{"provider":"vertex","context_window":1048576},{"id":"google/gemini-3.8-flash","provider":"openrouter","context_window":1048576}],"vision":true,"successor":"gemini-4-hydrogen","sort_order":31,"default_effort":"medium","preferred_provider":null},
{"id":"gemini-3-flash-preview","label":"Gemini 3 Flash","routes":[{"provider":"vertex","context_window":1048576},{"id":"google/gemini-3-flash-preview","provider":"openrouter","context_window":1048576}],"vision":true,"successor":"gemini-4-hydrogen","sort_order":32,"default_effort":"high","preferred_provider":null},
{"id":"gemini-4-argon","label":"Gemini 4 Argon","routes":[{"provider":"vertex","context_window":1048576}],"vision":true,"successor":"gemini-4-carbon","sort_order":28,"default_effort":"medium","preferred_provider":null},
{"id":"gemini-4-carbon","label":"Gemini 4 Carbon","routes":[{"provider":"github-copilot","context_window":1048576},{"provider":"vertex","context_window":1048576}],"vision":true,"successor":null,"sort_order":27,"default_effort":"medium","preferred_provider":null},
{"id":"gemini-4-hydrogen","label":"Gemini 4 Hydrogen","routes":[{"provider":"github-copilot","context_window":1048576},{"provider":"vertex","context_window":1048576},{"id":"google/gemini-4-hydrogen","provider":"openrouter","context_window":1048576}],"vision":true,"successor":null,"sort_order":29,"default_effort":"high","preferred_provider":null},
{"id":"gemini-4-neon","label":"Gemini 4 Neon","routes":[{"provider":"github-copilot","context_window":1048576},{"provider":"vertex","context_window":1048576}],"vision":true,"successor":null,"sort_order":26,"default_effort":"high","preferred_provider":null},
{"id":"gpt-5.2-codex","label":"GPT-5.2 Codex","routes":[{"provider":"chatgpt-plan"},{"provider":"openai"}],"vision":true,"successor":"gpt-6.2-sol","sort_order":45,"default_effort":null,"preferred_provider":null},
{"id":"gpt-5.3-codex","label":"GPT-5.3 Codex","routes":[{"provider":"chatgpt-plan"},{"provider":"github-copilot"},{"provider":"openai"}],"vision":true,"successor":"gpt-6.2-sol","sort_order":43,"default_effort":"medium","preferred_provider":null},
{"id":"gpt-5.3-codex-spark","label":"Codex Spark","routes":[{"provider":"chatgpt-plan"},{"provider":"openai"}],"vision":false,"successor":"gpt-6.2-sol","sort_order":44,"default_effort":null,"preferred_provider":null},
{"id":"gpt-5.4","label":"GPT-5.4","routes":[{"provider":"chatgpt-plan"},{"provider":"openai"}],"vision":true,"successor":"gpt-6.2-sol","sort_order":42,"default_effort":"none","preferred_provider":null},
{"id":"gpt-5.4-mini","label":"GPT-5.4 mini","routes":[{"provider":"chatgpt-plan","context_window":400000},{"provider":"openai","context_window":400000},{"id":"openai/gpt-5.4-mini","provider":"openrouter","context_window":400000}],"vision":true,"successor":"gpt-6-luna","sort_order":43,"default_effort":"none","preferred_provider":null},
{"id":"gpt-5.5","label":"GPT-5.5","routes":[{"provider":"chatgpt-plan","context_window":1050000},{"provider":"openai","context_window":1050000}],"vision":true,"successor":"gpt-6.2-sol","sort_order":41,"default_effort":"medium","preferred_provider":null},
{"id":"gpt-5.5-pro","label":"GPT-5.5 Pro","routes":[{"provider":"chatgpt-plan","context_window":1050000},{"provider":"openai","context_window":1050000}],"vision":true,"successor":"gpt-6.3-astra","sort_order":40,"default_effort":"high","preferred_provider":null},
{"id":"gpt-5.6-luna","label":"GPT-5.6 Luna","routes":[{"provider":"chatgpt-plan","context_window":1050000},{"provider":"github-copilot","context_window":1050000},{"provider":"openai","context_window":1050000},{"id":"openai/gpt-5.6-luna","provider":"openrouter","context_window":1050000}],"vision":true,"successor":"gpt-6-luna","sort_order":39,"default_effort":"medium","preferred_provider":null},
{"id":"gpt-5.6-sol","label":"GPT-5.6 Sol","routes":[{"provider":"chatgpt-plan","context_window":1050000},{"provider":"github-copilot","context_window":1050000},{"provider":"openai","context_window":1050000}],"vision":true,"successor":"gpt-6.2-sol","sort_order":37,"default_effort":"medium","preferred_provider":null},
{"id":"gpt-5.6-terra","label":"GPT-5.6 Terra","routes":[{"provider":"chatgpt-plan","context_window":1050000},{"provider":"openai","context_window":1050000}],"vision":true,"successor":"gpt-6.2-sol","sort_order":38,"default_effort":"medium","preferred_provider":null},
{"id":"gpt-6.1-sol","label":"GPT-6.1 Sol","routes":[{"provider":"chatgpt-plan","context_window":1050000},{"provider":"github-copilot","context_window":1050000},{"provider":"openai","context_window":1050000},{"id":"openai/gpt-6.1-sol","provider":"openrouter","context_window":1050000}],"vision":true,"successor":"gpt-6.2-sol","sort_order":36,"default_effort":"medium","preferred_provider":null},
{"id":"gpt-6.2-astra","label":"GPT-6.2 Astra","routes":[{"provider":"chatgpt-plan","context_window":1050000},{"provider":"github-copilot","context_window":1050000},{"provider":"openai","context_window":1050000}],"vision":true,"successor":null,"sort_order":34,"default_effort":null,"preferred_provider":null},
{"id":"gpt-6.2-sol","label":"GPT-6.2 Sol","routes":[{"provider":"chatgpt-plan","context_window":1050000},{"provider":"github-copilot","context_window":1050000},{"provider":"openai","context_window":1050000},{"id":"openai/gpt-6.2-sol","provider":"openrouter","context_window":1050000}],"vision":true,"successor":null,"sort_order":35,"default_effort":null,"preferred_provider":null},
{"id":"gpt-6.3-astra","label":"GPT-6.3 Astra","routes":[{"provider":"chatgpt-plan","context_window":1050000},{"provider":"github-copilot","context_window":1050000},{"provider":"openai","context_window":1050000},{"id":"openai/gpt-6.3-astra","provider":"openrouter","context_window":1050000}],"vision":true,"successor":null,"sort_order":33,"default_effort":null,"preferred_provider":null},
{"id":"gpt-6-astra","label":"GPT-6 Astra","routes":[{"provider":"chatgpt-plan","context_window":1050000},{"provider":"github-copilot","context_window":1050000},{"provider":"openai","context_window":1050000}],"vision":true,"successor":"gpt-6.3-astra","sort_order":36,"default_effort":null,"preferred_provider":null},
{"id":"gpt-6-luna","label":"GPT-6 Luna","routes":[{"provider":"chatgpt-plan","context_window":1050000},{"provider":"github-copilot","context_window":1050000},{"provider":"openai","context_window":1050000},{"id":"openai/gpt-6-luna","provider":"openrouter","context_window":1050000}],"vision":true,"successor":null,"sort_order":36,"default_effort":"medium","preferred_provider":null},
{"id":"grok-4.20","label":"Grok 4.20","routes":[{"provider":"xai","context_window":2000000}],"vision":false,"successor":"grok-4.6","sort_order":57,"default_effort":null,"preferred_provider":null},
{"id":"grok-4.3","label":"Grok 4.3","routes":[{"provider":"xai","context_window":1000000}],"vision":false,"successor":"grok-4.6","sort_order":58,"default_effort":"low","preferred_provider":null},
{"id":"grok-4.5","label":"Grok 4.5","routes":[{"provider":"github-copilot","context_window":500000},{"provider":"xai","context_window":500000}],"vision":false,"successor":"grok-4.6","sort_order":56,"default_effort":"high","preferred_provider":null},
{"id":"grok-4.6","label":"Grok 4.6","routes":[{"provider":"xai","context_window":500000}],"vision":false,"successor":null,"sort_order":55,"default_effort":"high","preferred_provider":null},
{"id":"hy3-free","label":"Hy3 (free)","routes":[{"provider":"opencode-free","context_window":190000}],"vision":false,"successor":null,"sort_order":65,"default_effort":null,"preferred_provider":null},
{"id":"laguna-s-2.1-free","label":"Laguna S 2.1 (free)","routes":[{"provider":"opencode-free","context_window":256000}],"vision":false,"successor":null,"sort_order":60,"default_effort":null,"preferred_provider":null},
{"id":"muse-spark-1.2-contributor-free","label":"Muse Spark 1.2 (free)","routes":[{"provider":"opencode-free","context_window":1048576}],"vision":false,"successor":null,"sort_order":64,"default_effort":null,"preferred_provider":null},
{"id":"nemotron-3.5-lightning-free","label":"Nemotron 3.5 Lightning (free)","routes":[{"provider":"opencode-free","context_window":262144}],"vision":false,"successor":null,"sort_order":61,"default_effort":null,"preferred_provider":null},
{"id":"nemotron-3-ultra-free","label":"Nemotron 3 Ultra (free)","routes":[{"provider":"opencode-free","context_window":1000000}],"vision":false,"successor":null,"sort_order":63,"default_effort":null,"preferred_provider":null},
{"id":"x-preview-f-free","label":"Ox Alpha (free)","routes":[{"provider":"opencode-free","context_window":1000000}],"vision":false,"successor":null,"sort_order":62,"default_effort":null,"preferred_provider":null},
{"id":"z-ai/glm-5.2","label":"GLM 5.2","routes":[{"provider":"openrouter","context_window":1048576}],"vision":false,"successor":null,"sort_order":50,"default_effort":null,"preferred_provider":null}
]$catalog$::jsonb);
