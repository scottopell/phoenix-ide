CREATE TABLE project_composition_parent_binding (
    singleton INTEGER PRIMARY KEY NOT NULL CHECK (singleton = 1),
    parent_path TEXT NOT NULL CHECK (length(trim(parent_path)) > 0),
    state TEXT NOT NULL CHECK (state IN ('reserved', 'ready')),
    device TEXT,
    file TEXT,
    birth TEXT,
    CHECK (
        (state = 'reserved' AND device IS NULL AND file IS NULL AND birth IS NULL)
        OR
        (state = 'ready' AND device IS NOT NULL AND file IS NOT NULL AND birth IS NOT NULL)
    )
);
CREATE TRIGGER project_composition_parent_binding_immutable
BEFORE UPDATE ON project_composition_parent_binding
WHEN OLD.singleton IS NOT NEW.singleton
  OR OLD.parent_path IS NOT NEW.parent_path
  OR OLD.state <> 'reserved'
  OR NEW.state <> 'ready'
BEGIN
    SELECT RAISE(ABORT, 'project composition parent binding is immutable');
END;
CREATE TRIGGER project_composition_parent_binding_no_delete
BEFORE DELETE ON project_composition_parent_binding
BEGIN
    SELECT RAISE(ABORT, 'project composition parent binding cannot be deleted');
END;
