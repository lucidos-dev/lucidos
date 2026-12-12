-- OpenAI documents no API default effort for GPT-6.3 Astra.
INSERT INTO models (id, label, routes, sort_order, source, vision, default_effort) VALUES
  ('gpt-6.3-astra', 'GPT-6.3 Astra',
   '[{"provider": "chatgpt-plan", "context_window": 1050000},
     {"provider": "openai", "context_window": 1050000},
     {"provider": "openrouter", "id": "openai/gpt-6.3-astra", "context_window": 1050000}]'::jsonb,
   33, 'builtin', TRUE, NULL)
ON CONFLICT (id) DO NOTHING;
