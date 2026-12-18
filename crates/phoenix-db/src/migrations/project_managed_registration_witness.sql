-- Existing checkout-only witnesses deliberately keep all four columns NULL.
ALTER TABLE product_creation_project_realized_roots ADD COLUMN registration_admin_name TEXT;
ALTER TABLE product_creation_project_realized_roots ADD COLUMN registration_identity_device TEXT;
ALTER TABLE product_creation_project_realized_roots ADD COLUMN registration_identity_file TEXT;
ALTER TABLE product_creation_project_realized_roots ADD COLUMN registration_identity_birth TEXT CHECK (
    (registration_admin_name IS NULL AND registration_identity_device IS NULL
        AND registration_identity_file IS NULL AND registration_identity_birth IS NULL)
    OR
    (typeof(registration_admin_name) = 'text' AND length(registration_admin_name) > 0
        AND registration_admin_name NOT IN ('.', '..')
        AND instr(registration_admin_name, '/') = 0 AND instr(registration_admin_name, char(92)) = 0
        AND instr(registration_admin_name, ':') = 0 AND instr(registration_admin_name, char(0)) = 0
        AND typeof(registration_identity_device) = 'text' AND length(registration_identity_device) > 0
        AND typeof(registration_identity_file) = 'text' AND length(registration_identity_file) > 0
        AND typeof(registration_identity_birth) = 'text' AND length(registration_identity_birth) > 0)
);
