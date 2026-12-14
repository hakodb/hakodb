use crate::document::hako_doc::HakoDoc;

/// A **keyed join** clause (issue #430): the outer row's field is looked up
/// in the inner collection - by the inner document's id, or by an inner
/// field with a secondary index.
///
/// The inner side must be **keyed**: a join on an inner field without an
/// index is refused (it would be a cross product in disguise).
///
/// ```
/// use hakodb::query::join::Join;
///
/// // the inner side is keyed by its id: the outer row's `author` holds it
/// let join = Join::by_id("authors", "author");
/// // the inner side is keyed by an indexed field: the outer row's `city`
/// // holds the city's name
/// let join = Join::by_field("cities", "city", "name");
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Join {
    /// The inner collection.
    pub collection: String,
    /// The inner field to join on (empty = the inner document's id).
    pub on_inner: String,
    /// The outer field that carries the join key.
    pub on_outer: String,
    /// The inner fields to take (empty = all of them).
    pub fields: Vec<String>,
}

impl Join {
    /// Join the inner side by its **document id**: the outer row's
    /// `on_outer` field holds the inner document's id.
    pub fn by_id(collection: &str, on_outer: &str) -> Self {
        Join {
            collection: collection.to_string(),
            on_inner: String::new(),
            on_outer: on_outer.to_string(),
            fields: Vec::new(),
        }
    }

    /// Join the inner side by an **indexed field**: the outer row's
    /// `on_outer` field holds the inner field's value. One outer row can
    /// match several inner rows (the index's posting list).
    ///
    /// The inner document must still carry the key: an update that changes
    /// an indexed field leaves the old posting in the index, so the join
    /// re-checks the fetched document (the same way the plain query path
    /// re-checks the filter).
    pub fn by_field(collection: &str, on_outer: &str, on_inner: &str) -> Self {
        Join {
            collection: collection.to_string(),
            on_inner: on_inner.to_string(),
            on_outer: on_outer.to_string(),
            fields: Vec::new(),
        }
    }

    /// The join's **reference** shape (issue #605, study #409 stage 3):
    /// the outer row's `on_outer` field holds a
    /// `Value::Reference { collection, doc_id }` and the inner row is the
    /// referenced document.
    ///
    /// The struct carries no mode - its fields are public, so a new field
    /// would break every literal construction (and the release would stop
    /// being a patch). The shape therefore lives in the method the join
    /// is used with: `Hako::join_references` reads the key as a
    /// **reference**, `Hako::join` reads it as an id string.
    ///
    /// ```
    /// use hakodb::query::join::Join;
    ///
    /// // the outer row's `author_ref` field holds a Reference value
    /// let join = Join::by_reference("authors", "author_ref");
    /// ```
    pub fn by_reference(collection: &str, on_outer: &str) -> Self {
        Join {
            collection: collection.to_string(),
            on_inner: String::new(),
            on_outer: on_outer.to_string(),
            fields: Vec::new(),
        }
    }

    /// Keep only these fields of the inner document (empty = all of them).
    pub fn with_fields(mut self, fields: &[&str]) -> Self {
        self.fields = fields.iter().map(|f| f.to_string()).collect();
        self
    }
}

/// One joined row (issue #430): the outer document and the inner document
/// it matched. A joined row is never confused with a stored document - it
/// keeps both sides apart.
#[derive(Debug, Clone, PartialEq)]
pub struct JoinRow {
    /// The outer document's id.
    pub outer_id: String,
    /// The outer document.
    pub outer: HakoDoc,
    /// The inner document's id.
    pub inner_id: String,
    /// The inner document.
    pub inner: HakoDoc,
}
