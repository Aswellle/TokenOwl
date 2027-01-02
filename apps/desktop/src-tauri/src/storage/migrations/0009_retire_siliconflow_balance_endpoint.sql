-- SiliconFlow retired /user/info on 2026-08-14 (release note of 2026-08-11)
-- and has published no replacement. Accounts created while the manifest still
-- declared it carry the endpoint in config_json, so every refresh requested a
-- dead endpoint and failed the balance metric. Drop that endpoint, the mappings
-- that read it and the balance capability from those rows only: any other
-- provider, and a row whose endpoint is not the retired path, is left alone.
-- A row whose config is not valid JSON is skipped rather than failing the
-- migration (CASE evaluates json_extract only after json_valid).
UPDATE providers
SET config_json = json_set(
        json_remove(config_json, '$.balanceEndpoint', '$.fieldMappings'),
        '$.capabilities.balance',
        json('false')
    )
WHERE id LIKE 'siliconflow:%'
  AND CASE
        WHEN json_valid(config_json) THEN json_extract(config_json, '$.balanceEndpoint')
      END = '/user/info';
