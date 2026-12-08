-- Tasks a task builds on: its participants may read them (D131).
ALTER TABLE tasks ADD COLUMN related TEXT NOT NULL DEFAULT '[]';
