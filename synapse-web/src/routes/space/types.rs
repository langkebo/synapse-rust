use super::*;

/// The `CreateSpaceBody` struct.
#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct CreateSpaceBody {
    #[validate(length(min = 1, max = 255))]
    /// The `room_id` field.
    pub room_id: String,
    #[validate(length(max = 255))]
    /// The `name` field.
    pub name: Option<String>,
    #[validate(length(max = 1000))]
    /// The `topic` field.
    pub topic: Option<String>,
    #[validate(length(max = 2048))]
    /// The `avatar_url` field.
    pub avatar_url: Option<String>,
    #[validate(length(max = 50))]
    /// The `join_rule` field.
    pub join_rule: Option<String>,
    #[validate(length(max = 50))]
    /// The `visibility` field.
    pub visibility: Option<String>,
    /// The `is_public` field.
    pub is_public: Option<bool>,
    #[validate(length(max = 255))]
    /// The `parent_space_id` field.
    pub parent_space_id: Option<String>,
}

impl CreateSpaceBody {
    /// See [`into_request`].
    pub fn into_request(self, creator: String) -> synapse_services::room::space::CreateSpaceRequest {
        synapse_services::room::space::CreateSpaceRequest {
            room_id: self.room_id,
            name: self.name,
            topic: self.topic,
            avatar_url: self.avatar_url,
            creator,
            join_rule: self.join_rule,
            visibility: self.visibility,
            is_public: self.is_public,
            parent_space_id: self.parent_space_id,
        }
    }
}

/// The `AddChildBody` struct.
#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct AddChildBody {
    #[validate(length(min = 1, max = 255))]
    /// The `room_id` field.
    pub room_id: String,
    #[validate(length(max = 100))]
    /// The `via_servers` field.
    pub via_servers: Vec<String>,
    /// The `suggested` field.
    pub suggested: Option<bool>,
}

impl AddChildBody {
    /// See [`into_request`].
    pub fn into_request(self, space_id: String, sender: String) -> synapse_services::room::space::AddChildRequest {
        synapse_services::room::space::AddChildRequest {
            space_id,
            room_id: self.room_id,
            sender,
            is_suggested: self.suggested.unwrap_or(false),
            via_servers: self.via_servers,
        }
    }
}

/// The `UpdateSpaceBody` struct.
#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct UpdateSpaceBody {
    #[validate(length(max = 255))]
    /// The `name` field.
    pub name: Option<String>,
    #[validate(length(max = 1000))]
    /// The `topic` field.
    pub topic: Option<String>,
    #[validate(length(max = 2048))]
    /// The `avatar_url` field.
    pub avatar_url: Option<String>,
    #[validate(length(max = 50))]
    /// The `join_rule` field.
    pub join_rule: Option<String>,
    #[validate(length(max = 50))]
    /// The `visibility` field.
    pub visibility: Option<String>,
    /// The `is_public` field.
    pub is_public: Option<bool>,
}

impl UpdateSpaceBody {
    /// See [`into_request`].
    pub fn into_request(self) -> synapse_services::room::space::UpdateSpaceRequest {
        let mut request = synapse_services::room::space::UpdateSpaceRequest::new();

        if let Some(name) = self.name {
            request = request.name(name);
        }
        if let Some(topic) = self.topic {
            request = request.topic(topic);
        }
        if let Some(avatar_url) = self.avatar_url {
            request = request.avatar_url(avatar_url);
        }
        if let Some(join_rule) = self.join_rule {
            request = request.join_rule(join_rule);
        }
        if let Some(visibility) = self.visibility {
            request = request.visibility(visibility);
        }
        if let Some(is_public) = self.is_public {
            request = request.is_public(is_public);
        }

        request
    }
}

/// The `SpaceInviteUserBody` struct.
///
/// Named with a `Space` prefix because `handlers::room::members` already
/// defines an `InviteUserBody` with a wider 3PID surface; two distinct
/// definitions sharing one name made the handler/body mapping ambiguous.
#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct SpaceInviteUserBody {
    #[validate(length(min = 1, max = 255))]
    /// The `user_id` field.
    pub user_id: String,
}

/// The `PaginationQuery` struct.
#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct PaginationQuery {
    #[validate(range(min = 0, max = 1000))]
    /// The `limit` field.
    pub limit: Option<i64>,
    /// The `from` field.
    pub from: Option<String>,
}

/// The `SearchQuery` struct.
#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct SearchQuery {
    #[serde(alias = "search_term")]
    #[validate(length(min = 1, max = 500))]
    /// The `query` field.
    pub query: String,
    #[validate(range(min = 0, max = 100))]
    /// The `limit` field.
    pub limit: Option<i64>,
}

/// The `HierarchyQuery` struct.
#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct HierarchyQuery {
    #[validate(range(min = 1, max = 20))]
    /// The `max_depth` field.
    pub max_depth: Option<i32>,
    /// Legacy `/hierarchy` limit; handler clamps to `1..=100`.
    pub limit: Option<i64>,
}

/// The `StatisticsQuery` struct.
#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct StatisticsQuery {
    #[validate(range(min = 1, max = 500))]
    /// The `limit` field.
    pub limit: Option<i64>,
}

/// The `SpaceResponse` struct.
#[derive(Debug, Serialize)]
pub struct SpaceResponse {
    /// The `space_id` field.
    pub space_id: String,
    /// The `room_id` field.
    pub room_id: String,
    /// The `name` field.
    pub name: Option<String>,
    /// The `topic` field.
    pub topic: Option<String>,
    /// The `avatar_url` field.
    pub avatar_url: Option<String>,
    /// The `creator` field.
    pub creator: String,
    /// The `join_rule` field.
    pub join_rule: String,
    /// The `visibility` field.
    pub visibility: Option<String>,
    /// The `is_public` field.
    pub is_public: bool,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `updated_ts` field.
    pub updated_ts: Option<i64>,
    /// The `parent_space_id` field.
    pub parent_space_id: Option<String>,
}

impl From<synapse_services::room::space::Space> for SpaceResponse {
    fn from(space: synapse_services::room::space::Space) -> Self {
        Self {
            space_id: space.space_id,
            room_id: space.room_id,
            name: space.name,
            topic: space.topic,
            avatar_url: space.avatar_url,
            creator: space.creator,
            join_rule: space.join_rule,
            visibility: space.visibility,
            is_public: space.is_public,
            created_ts: space.created_ts,
            updated_ts: space.updated_ts,
            parent_space_id: space.parent_space_id,
        }
    }
}

/// The `SpaceChildResponse` struct.
#[derive(Debug, Serialize)]
pub struct SpaceChildResponse {
    /// The `space_id` field.
    pub space_id: String,
    /// The `room_id` field.
    pub room_id: String,
    /// The `via_servers` field.
    pub via_servers: Vec<String>,
    /// The `sender` field.
    pub sender: String,
    /// The `is_suggested` field.
    pub is_suggested: bool,
    /// The `added_ts` field.
    pub added_ts: i64,
}

impl From<synapse_services::room::space::SpaceChild> for SpaceChildResponse {
    fn from(child: synapse_services::room::space::SpaceChild) -> Self {
        Self {
            space_id: child.space_id,
            room_id: child.room_id,
            via_servers: child.via_servers,
            sender: child.sender,
            is_suggested: child.is_suggested,
            added_ts: child.added_ts,
        }
    }
}

/// The `SpaceMemberResponse` struct.
#[derive(Debug, Serialize)]
pub struct SpaceMemberResponse {
    /// The `space_id` field.
    pub space_id: String,
    /// The `user_id` field.
    pub user_id: String,
    /// The `membership` field.
    pub membership: String,
    /// The `joined_ts` field.
    pub joined_ts: i64,
    /// The `inviter` field.
    pub inviter: Option<String>,
}

impl From<synapse_services::room::space::SpaceMember> for SpaceMemberResponse {
    fn from(member: synapse_services::room::space::SpaceMember) -> Self {
        Self {
            space_id: member.space_id,
            user_id: member.user_id,
            membership: member.membership,
            joined_ts: member.joined_ts,
            inviter: member.inviter,
        }
    }
}

/// The `SpaceHierarchyResponse` struct.
#[derive(Debug, Serialize)]
pub struct SpaceHierarchyResponse {
    /// The `space` field.
    pub space: SpaceResponse,
    /// The `children` field.
    pub children: Vec<SpaceChildResponse>,
    /// The `members` field.
    pub members: Vec<SpaceMemberResponse>,
    /// The `rooms` field.
    pub rooms: Vec<synapse_services::room::space::SpaceHierarchyRoom>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_create_space_body() {
        let body = CreateSpaceBody {
            room_id: "!room:example.com".to_string(),
            name: Some("My Space".to_string()),
            topic: Some("A test space".to_string()),
            avatar_url: Some("mxc://example.com/avatar".to_string()),
            join_rule: Some("invite".to_string()),
            visibility: Some("private".to_string()),
            is_public: Some(false),
            parent_space_id: None,
        };

        assert_eq!(body.room_id, "!room:example.com");
        assert!(body.name.is_some());
    }

    #[test]
    fn test_add_child_body() {
        let body = AddChildBody {
            room_id: "!child:example.com".to_string(),
            via_servers: vec!["example.com".to_string()],
            suggested: Some(true),
        };

        assert_eq!(body.room_id, "!child:example.com");
        assert!(!body.via_servers.is_empty());
    }

    #[test]
    fn test_create_space_body_into_request_preserves_fields() {
        let body = CreateSpaceBody {
            room_id: "!room:example.com".to_string(),
            name: Some("My Space".to_string()),
            topic: Some("A test space".to_string()),
            avatar_url: Some("mxc://example.com/avatar".to_string()),
            join_rule: Some("invite".to_string()),
            visibility: Some("private".to_string()),
            is_public: Some(false),
            parent_space_id: Some("!parent:example.com".to_string()),
        };

        let request = body.into_request("@alice:example.com".to_string());

        assert_eq!(request.room_id, "!room:example.com");
        assert_eq!(request.creator, "@alice:example.com");
        assert_eq!(request.parent_space_id.as_deref(), Some("!parent:example.com"));
    }

    #[test]
    fn test_create_space_body_into_request_preserves_absent_optional_fields() {
        let body = CreateSpaceBody {
            room_id: "!room:example.com".to_string(),
            name: None,
            topic: None,
            avatar_url: None,
            join_rule: None,
            visibility: None,
            is_public: None,
            parent_space_id: None,
        };

        let request = body.into_request("@alice:example.com".to_string());

        assert_eq!(request.room_id, "!room:example.com");
        assert_eq!(request.creator, "@alice:example.com");
        assert!(request.name.is_none());
        assert!(request.topic.is_none());
        assert!(request.avatar_url.is_none());
        assert!(request.join_rule.is_none());
        assert!(request.visibility.is_none());
        assert_eq!(request.is_public, None);
        assert!(request.parent_space_id.is_none());
    }

    #[test]
    fn test_add_child_body_into_request_defaults_suggested_to_false() {
        let body = AddChildBody {
            room_id: "!child:example.com".to_string(),
            via_servers: vec!["example.com".to_string()],
            suggested: None,
        };

        let request = body.into_request("!space:example.com".to_string(), "@bob:example.com".to_string());

        assert_eq!(request.space_id, "!space:example.com");
        assert_eq!(request.sender, "@bob:example.com");
        assert!(!request.is_suggested);
    }

    #[test]
    fn test_add_child_body_into_request_preserves_explicit_suggested_and_via_servers() {
        let body = AddChildBody {
            room_id: "!child:example.com".to_string(),
            via_servers: vec!["example.com".to_string(), "backup.example.com".to_string()],
            suggested: Some(true),
        };

        let request = body.into_request("!space:example.com".to_string(), "@bob:example.com".to_string());

        assert_eq!(request.room_id, "!child:example.com");
        assert_eq!(request.space_id, "!space:example.com");
        assert_eq!(request.via_servers, vec!["example.com".to_string(), "backup.example.com".to_string()]);
        assert!(request.is_suggested);
    }

    #[test]
    fn test_update_space_body() {
        let body = UpdateSpaceBody {
            name: Some("Updated Name".to_string()),
            topic: Some("Updated topic".to_string()),
            avatar_url: None,
            join_rule: Some("public".to_string()),
            visibility: Some("public".to_string()),
            is_public: Some(true),
        };

        assert!(body.name.is_some());
        assert!(body.avatar_url.is_none());
    }

    #[test]
    fn test_update_space_body_into_request_preserves_optional_fields() {
        let body = UpdateSpaceBody {
            name: Some("Updated Name".to_string()),
            topic: Some("Updated topic".to_string()),
            avatar_url: Some("mxc://example.com/updated".to_string()),
            join_rule: Some("public".to_string()),
            visibility: Some("public".to_string()),
            is_public: Some(true),
        };

        let request = body.into_request();

        assert_eq!(request.name.as_deref(), Some("Updated Name"));
        assert_eq!(request.topic.as_deref(), Some("Updated topic"));
        assert_eq!(request.avatar_url.as_deref(), Some("mxc://example.com/updated"));
        assert_eq!(request.join_rule.as_deref(), Some("public"));
        assert_eq!(request.visibility.as_deref(), Some("public"));
        assert_eq!(request.is_public, Some(true));
    }

    #[test]
    fn test_update_space_body_into_request_preserves_absent_optional_fields() {
        let body = UpdateSpaceBody {
            name: None,
            topic: None,
            avatar_url: None,
            join_rule: None,
            visibility: None,
            is_public: None,
        };

        let request = body.into_request();

        assert!(request.name.is_none());
        assert!(request.topic.is_none());
        assert!(request.avatar_url.is_none());
        assert!(request.join_rule.is_none());
        assert!(request.visibility.is_none());
        assert_eq!(request.is_public, None);
    }

    #[test]
    fn test_pagination_query() {
        let query = PaginationQuery { limit: Some(100), from: Some("123|!space:example.com".to_string()) };

        assert_eq!(query.limit, Some(100));
        assert_eq!(query.from.as_deref(), Some("123|!space:example.com"));
    }

    #[test]
    fn test_search_query() {
        let query = SearchQuery { query: "test space".to_string(), limit: Some(10) };

        assert_eq!(query.query, "test space");
        assert_eq!(query.limit, Some(10));
    }

    #[test]
    fn test_hierarchy_query() {
        let query = HierarchyQuery { max_depth: Some(3), limit: Some(50) };

        assert_eq!((query.max_depth, query.limit), (Some(3), Some(50)));
    }

    #[test]
    fn test_space_response_structure() {
        let response = SpaceResponse {
            space_id: "space_123".to_string(),
            room_id: "!room:example.com".to_string(),
            name: Some("Test Space".to_string()),
            topic: None,
            avatar_url: None,
            creator: "@admin:example.com".to_string(),
            join_rule: "invite".to_string(),
            visibility: Some("private".to_string()),
            is_public: false,
            created_ts: 1234567890,
            updated_ts: None,
            parent_space_id: None,
        };

        assert_eq!(response.space_id, "space_123");
        assert!(!response.is_public);
    }

    #[test]
    fn test_invite_user_body() {
        let body = SpaceInviteUserBody { user_id: "@alice:example.com".to_string() };

        assert!(body.user_id.starts_with('@'));
    }

    #[test]
    fn test_space_hierarchy_response_contains_rooms_field() {
        use synapse_services::room::space::SpaceHierarchyRoom;

        let response = SpaceHierarchyResponse {
            space: SpaceResponse {
                space_id: "space_1".to_string(),
                room_id: "!space:example.com".to_string(),
                name: Some("Test Space".to_string()),
                topic: None,
                avatar_url: None,
                creator: "@admin:example.com".to_string(),
                join_rule: "invite".to_string(),
                visibility: Some("private".to_string()),
                is_public: false,
                created_ts: 1234567890,
                updated_ts: None,
                parent_space_id: None,
            },
            children: vec![],
            members: vec![],
            rooms: vec![SpaceHierarchyRoom {
                room_id: "!child:example.com".to_string(),
                name: Some("Child Room".to_string()),
                topic: None,
                avatar_url: None,
                join_rule: "invite".to_string(),
                world_readable: false,
                guest_can_join: false,
                num_joined_members: 5,
                room_type: Some("m.room".to_string()),
                children_state: vec![],
            }],
        };

        assert!(!response.rooms.is_empty());
        assert_eq!(response.rooms[0].room_id, "!child:example.com");
        assert_eq!(response.rooms[0].name.as_deref(), Some("Child Room"));
    }

    #[test]
    fn test_space_hierarchy_response_serialization_includes_rooms() {
        use synapse_services::room::space::SpaceHierarchyRoom;

        let response = SpaceHierarchyResponse {
            space: SpaceResponse {
                space_id: "s1".to_string(),
                room_id: "!r1:example.com".to_string(),
                name: None,
                topic: None,
                avatar_url: None,
                creator: "@a:example.com".to_string(),
                join_rule: "invite".to_string(),
                visibility: None,
                is_public: false,
                created_ts: 0,
                updated_ts: None,
                parent_space_id: None,
            },
            children: vec![],
            members: vec![],
            rooms: vec![SpaceHierarchyRoom {
                room_id: "!r2:example.com".to_string(),
                name: None,
                topic: None,
                avatar_url: None,
                join_rule: "public".to_string(),
                world_readable: true,
                guest_can_join: true,
                num_joined_members: 10,
                room_type: Some("m.room".to_string()),
                children_state: vec![],
            }],
        };

        let json = serde_json::to_value(&response).expect("Should serialize");
        assert!(json.get("rooms").is_some());
        assert!(json.get("space").is_some());
        assert!(json.get("rooms").unwrap().as_array().unwrap().len() == 1);
    }
}
