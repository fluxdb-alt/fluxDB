impl AppController {
    fn dispatch_ai_table_page(&mut self, command: AppCommand) -> AppEvent {
        match command {
            AppCommand::BrowseAiTableObjects {
                connection_id,
                parent,
            } => self.browse_ai_table_objects(connection_id, parent),
            AppCommand::FinishAiTableObjects {
                connection_id,
                parent,
                objects,
            } => {
                let Some(connection) = self
                    .state
                    .connections
                    .iter_mut()
                    .find(|c| c.config.id == connection_id)
                else {
                    return self.fail(editor_error("page_query_unavailable"));
                };
                if objects
                    .iter()
                    .any(|object| object.path.connection_id != connection_id)
                {
                    return self.fail(editor_error("page_query_invalid"));
                }
                if let Some(parent) = parent.as_ref() {
                    replace_loaded_children(&mut connection.objects, parent, objects.clone());
                } else {
                    replace_connection_level0(connection, objects.clone());
                }
                connection.connected = true;
                connection.expanded = true;
                AppEvent::ObjectsLoaded(parent, objects)
            }
            _ => self.fail(editor_error("page_query_invalid")),
        }
    }
}
