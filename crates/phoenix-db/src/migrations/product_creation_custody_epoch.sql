CREATE TABLE product_creation_custody_epoch (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    reservation_events INTEGER NOT NULL CHECK (reservation_events >= 0)
);
INSERT INTO product_creation_custody_epoch VALUES (1, 0);
CREATE TRIGGER product_creation_reservation_deleted
AFTER DELETE ON product_creation_resource_reservations
BEGIN
    UPDATE product_creation_custody_epoch
    SET reservation_events = reservation_events + 1
    WHERE singleton = 1;
END;
CREATE TRIGGER product_creation_reservation_inserted
AFTER INSERT ON product_creation_resource_reservations
BEGIN
    UPDATE product_creation_custody_epoch
    SET reservation_events = reservation_events + 1
    WHERE singleton = 1;
END;
CREATE TRIGGER product_creation_reservation_updated
AFTER UPDATE ON product_creation_resource_reservations
BEGIN
    UPDATE product_creation_custody_epoch
    SET reservation_events = reservation_events + 1
    WHERE singleton = 1;
END;
