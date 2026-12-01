-- Revision 0012 (task metrics): the `task_metrics` table and its indexes: one row per recorded numeric
-- metric of a task in a round. Recording the same (task, round, metric) again appends a row;
-- the current value is the newest row for that key, so the earlier values stay in the table as history.
-- Statements are separated by a line holding `----`.
----
CREATE TABLE task_metrics (
	id VARCHAR NOT NULL, 
	workspace_id VARCHAR NOT NULL, 
	task_id VARCHAR NOT NULL, 
	round VARCHAR(200) NOT NULL, 
	seq INTEGER NOT NULL, 
	metric VARCHAR(200) NOT NULL, 
	value REAL NOT NULL, 
	unit VARCHAR(64), 
	source VARCHAR(500), 
	recorded_at VARCHAR(32) NOT NULL, 
	CONSTRAINT pk_task_metrics PRIMARY KEY (id), 
	CONSTRAINT fk_task_metrics_task_id_tasks FOREIGN KEY(task_id) REFERENCES tasks (id) ON DELETE CASCADE, 
	CONSTRAINT fk_task_metrics_workspace_id_workspaces FOREIGN KEY(workspace_id) REFERENCES workspaces (id) ON DELETE RESTRICT
)
----
CREATE INDEX ix_task_metrics_task_round_metric ON task_metrics (task_id, round, metric)
----
CREATE INDEX ix_task_metrics_workspace_id ON task_metrics (workspace_id)
