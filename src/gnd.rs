use crate::external_id::*;
use crate::external_importer::*;
use crate::meta_item::*;
use crate::properties::*;
use crate::utility::Utility;
use anyhow::Result;
use async_trait::async_trait;
use wikimisc::wikibase::{EntityTrait, LocaleString, Reference, Snak, StatementRank};

#[derive(Clone, Debug)]
pub struct GND {
    record: gnd::Record,
}

#[async_trait]
impl ExternalImporter for GND {
    fn my_property(&self) -> usize {
        P_GND
    }

    fn my_id(&self) -> String {
        self.record.id.as_str().to_owned()
    }

    fn my_stated_in(&self) -> &str {
        "Q36578"
    }

    fn get_graph_text(&self) -> String {
        serde_json::to_string_pretty(&self.record).unwrap_or_default()
    }

    fn primary_language(&self) -> String {
        String::from("de")
    }

    fn get_key_url(&self, _key: &str) -> String {
        self.record.id.uri()
    }

    fn transform_label(&self, s: &str) -> String {
        self.transform_label_last_first_name(s)
    }

    // GND should not be used as a reference for country of citizenship (P27),
    // as its notion of "country" (geographicAreaCode) is broader than citizenship.
    fn get_ref_for_property(&self, property: usize) -> Vec<Reference> {
        if property == P_COUNTRY_OF_CITIZENSHIP {
            vec![]
        } else {
            self.get_ref()
        }
    }

    fn add_own_id(&self, ret: &mut MetaItem) -> Result<()> {
        let mut statement = self.new_statement_string(self.my_property(), &self.my_id());

        if matches!(self.record.entity, gnd::Entity::NamePlaceholder(_)) {
            statement.set_rank(StatementRank::Deprecated);
            let snak = Snak::new_item("P2241", "Q68648103");
            statement.add_qualifier_snak(snak);
        }

        ret.add_claim(statement);
        Ok(())
    }

    async fn add_instance_of(&self, ret: &mut MetaItem) -> Result<()> {
        let Some(entity_type) = self.record.types.first() else {
            return Ok(());
        };
        let _ = match entity_type {
            gnd::EntityType::DifferentiatedPerson => {
                ret.add_claim(self.new_statement_item(P_INSTANCE_OF, "Q5"))
            }
            other => ret.add_prop_text(ExternalId::new(P_INSTANCE_OF, other.iri())),
        };
        Ok(())
    }

    async fn add_same_as(&self, ret: &mut MetaItem) -> Result<()> {
        for link in &self.record.same_as {
            if do_not_use_external_url(&link.url) {
                continue;
            }
            let _ = match self.url2external_id(&link.url) {
                Some(extid) => {
                    if extid.check_if_valid().await? {
                        ret.add_claim(self.new_statement_string(extid.property(), extid.id()))
                    } else {
                        None
                    }
                }
                None => None,
            };
        }
        Ok(())
    }

    async fn add_gender(&self, ret: &mut MetaItem) -> Result<()> {
        if let gnd::Entity::Person(person) = &self.record.entity {
            for gender in &person.gender {
                let _ = match gender {
                    gnd::Gender::Male => {
                        ret.add_claim(self.new_statement_item(P_SEX_OR_GENDER, "Q6581097"))
                    }
                    gnd::Gender::Female => {
                        ret.add_claim(self.new_statement_item(P_SEX_OR_GENDER, "Q6581072"))
                    }
                    other => ret.add_prop_text(ExternalId::new(P_SEX_OR_GENDER, other.iri())),
                };
            }
        }
        Ok(())
    }

    fn add_label_aliases(&self, ret: &mut MetaItem) -> Result<()> {
        let language = self.primary_language();
        self.add_label_or_alias(ret, &language, &self.record.preferred_name);
        for name in &self.record.variant_names {
            if name.matches_language(&language) {
                self.add_label_or_alias(ret, &language, name.as_str());
            }
        }
        Ok(())
    }

    async fn run(&self) -> Result<MetaItem> {
        let mut ret = MetaItem::new();
        self.add_the_usual(&mut ret).await?;
        ret.item.descriptions_mut().clear(); // Descriptions are usually nonsense
        ret.item.aliases_mut().clear(); // GND aliases are unreliable and should never be imported

        self.add_nationality(&mut ret).await;
        self.add_entity(&mut ret).await;

        self.try_rescue_prop_text(&mut ret).await?;
        ret.cleanup();
        Ok(ret)
    }
}

impl GND {
    pub async fn new(id: &str) -> Result<Self> {
        let id: gnd::GndId = id.parse()?;
        let client = Utility::gnd_client()?;
        let record = client.get(&id).await?;
        Ok(Self { record })
    }

    fn add_label_or_alias(&self, ret: &mut MetaItem, language: &str, s: &str) {
        let s = self.transform_label(s);
        let s = self.limit_string_length(&s);
        match ret.item.label_in_locale(language) {
            None => ret.item.labels_mut().push(LocaleString::new(language, &s)),
            Some(label) => {
                if label != s && label != self.transform_label(&s) {
                    ret.item.aliases_mut().push(LocaleString::new(language, &s));
                }
            }
        }
    }

    async fn add_nationality(&self, ret: &mut MetaItem) {
        for code in &self.record.geographic_area_codes {
            let Some(country_code) = code.strip_prefix("XA-") else {
                continue;
            };
            let ext_id = ExternalId::new(P_ISO_3166_1_ALPHA_2, country_code);
            let _ = match ext_id.wikidata_item().await {
                Some(item) => {
                    ret.add_claim(self.new_statement_item(P_COUNTRY_OF_CITIZENSHIP, &item))
                }
                None => ret.add_prop_text(ext_id),
            };
        }
    }

    async fn add_entity(&self, ret: &mut MetaItem) {
        match &self.record.entity {
            gnd::Entity::Person(person) => self.add_person(person, ret).await,
            gnd::Entity::CorporateBody(corporate) => self.add_corporate(corporate, ret).await,
            gnd::Entity::Place(place) => self.add_place(place, ret).await,
            gnd::Entity::Work(work) => self.add_work(work, ret).await,
            gnd::Entity::ConferenceOrEvent(event) => self.add_event(event, ret).await,
            gnd::Entity::Family(family) => self.add_relations(&family.relations, ret).await,
            gnd::Entity::SubjectHeading(subject) => {
                self.add_relations(&subject.relations, ret).await;
            }
            _ => {}
        }
    }

    async fn add_person(&self, person: &gnd::Person, ret: &mut MetaItem) {
        if let Some(date) = &person.date_of_birth {
            self.add_gnd_date(date, P_DATE_OF_BIRTH, ret);
        }
        if let Some(date) = &person.date_of_death {
            self.add_gnd_date(date, P_DATE_OF_DEATH, ret);
        }
        if let Some(link) = &person.place_of_birth {
            self.add_gnd_link(&link.id, P_PLACE_OF_BIRTH, ret).await;
        }
        if let Some(link) = &person.place_of_death {
            self.add_gnd_link(&link.id, P_PLACE_OF_DEATH, ret).await;
        }
        self.add_relations(&person.relations, ret).await;
        for link in &person.fields_of_study {
            self.add_gnd_link(&link.id, P_FIELD_OF_WORK, ret).await;
        }
        for link in &person.occupations {
            self.add_gnd_link(&link.id, P_OCCUPATION, ret).await;
        }
        for link in &person.places_of_activity {
            self.add_gnd_link(&link.id, P_WORK_LOCATION, ret).await;
        }
        for link in &person.affiliations {
            self.add_gnd_link(&link.id, P_AFFILIATION, ret).await;
        }
        if let Some(period) = &person.period_of_activity {
            self.add_activity_period(period, ret);
        }
    }

    async fn add_corporate(&self, corporate: &gnd::CorporateBody, ret: &mut MetaItem) {
        if let Some(date) = &corporate.date_of_founding {
            self.add_gnd_date(date, P_INCEPTION, ret);
        }
        if let Some(date) = &corporate.date_of_termination {
            self.add_gnd_date(date, P_DISSOLVED, ret);
        }
        for link in &corporate.place_of_business {
            self.add_gnd_link(&link.id, P_HEADQUARTERS_LOCATION, ret)
                .await;
        }
        for link in &corporate.predecessors {
            self.add_gnd_link(&link.id, P_FOLLOWS, ret).await;
        }
        for link in &corporate.successors {
            self.add_gnd_link(&link.id, P_FOLLOWED_BY, ret).await;
        }
        if let Some(name) = &corporate.abbreviated_name {
            self.add_short_name(name, ret);
        }
        self.add_relations(&corporate.relations, ret).await;
    }

    async fn add_place(&self, place: &gnd::Place, ret: &mut MetaItem) {
        for coordinates in &place.coordinates {
            ret.add_claim(self.new_statement_coordinate(
                P_COORDINATE_LOCATION,
                coordinates.latitude,
                coordinates.longitude,
            ));
        }
        if let Some(date) = &place.date_of_establishment {
            self.add_gnd_date(date, P_INCEPTION, ret);
        }
        if let Some(name) = &place.abbreviated_name {
            self.add_short_name(name, ret);
        }
        self.add_relations(&place.relations, ret).await;
    }

    async fn add_work(&self, work: &gnd::Work, ret: &mut MetaItem) {
        for link in &work.first_authors {
            self.add_gnd_link(&link.id, P_AUTHOR, ret).await;
        }
        if let Some(period) = &work.date_of_publication
            && period.end.is_none()
            && let Some(start) = &period.start
        {
            self.add_gnd_date(start, P_PUBLICATION_DATE, ret);
        }
        self.add_relations(&work.relations, ret).await;
    }

    async fn add_event(&self, event: &gnd::ConferenceOrEvent, ret: &mut MetaItem) {
        for link in &event.places {
            self.add_gnd_link(&link.id, P_LOCATION, ret).await;
        }
        for period in &event.periods {
            if let Some(start) = &period.start {
                self.add_gnd_time(start, P_START_TIME, ret);
            }
            if let Some(end) = &period.end {
                self.add_gnd_time(end, P_END_TIME, ret);
            }
        }
        for link in &event.organizers {
            self.add_gnd_link(&link.id, P_ORGANIZER, ret).await;
        }
        for link in &event.participants {
            self.add_gnd_link(&link.id, P_PARTICIPANT, ret).await;
        }
        self.add_relations(&event.relations, ret).await;
    }

    async fn add_relations(&self, relations: &[gnd::Relation], ret: &mut MetaItem) {
        for relation in relations {
            if let Some(property) = relation_property(relation.kind) {
                self.add_gnd_link(&relation.target.id, property, ret).await;
            }
        }
    }

    async fn add_gnd_link(&self, id: &gnd::GndId, property: usize, ret: &mut MetaItem) {
        if let Some(item) = ExternalId::new(self.my_property(), id.as_str())
            .wikidata_item()
            .await
        {
            ret.add_claim(self.new_statement_item(property, &item));
        } else {
            let _ = ret.add_prop_text(ExternalId::new(property, &id.uri()));
        }
    }

    fn add_gnd_date(&self, date: &gnd::GndDate, property: usize, ret: &mut MetaItem) {
        let s = date.to_string();
        match ret.parse_date(&s) {
            Some(date) => {
                ret.add_claim(self.new_statement_time(property, &date));
            }
            None => {
                let _ = ret.add_prop_text(ExternalId::new(property, &s));
            }
        }
    }

    fn add_gnd_time(&self, date: &gnd::GndDate, property: usize, ret: &mut MetaItem) {
        if let Some(date) = ret.parse_date(&date.to_string()) {
            ret.add_claim(self.new_statement_time(property, &date));
        }
    }

    fn add_activity_period(&self, period: &gnd::Period, ret: &mut MetaItem) {
        match (&period.start, &period.end) {
            (Some(start), None) => self.add_gnd_time(start, P_FLORUIT, ret),
            (Some(start), Some(end)) => {
                self.add_gnd_time(start, P_WORK_PERIOD_START, ret);
                self.add_gnd_time(end, P_WORK_PERIOD_END, ret);
            }
            (None, Some(end)) => self.add_gnd_time(end, P_WORK_PERIOD_END, ret),
            (None, None) => {}
        }
    }

    fn add_short_name(&self, name: &str, ret: &mut MetaItem) {
        let name = self.limit_string_length(name);
        ret.add_claim(self.new_statement_monolingual_text(
            P_SHORT_NAME,
            &self.primary_language(),
            &name,
        ));
    }
}

fn relation_property(kind: gnd::RelationKind) -> Option<usize> {
    match kind {
        gnd::RelationKind::HasChild => Some(P_CHILD),
        gnd::RelationKind::HasSibling => Some(P_SIBLING),
        gnd::RelationKind::HasSpouse => Some(P_SPOUSE),
        gnd::RelationKind::HasTeacher => Some(P_STUDENT_OF),
        gnd::RelationKind::HasAffiliation => Some(P_AFFILIATION),
        gnd::RelationKind::IsMemberOf => Some(P_MEMBER_OF),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::url_override;
    use serial_test::serial;
    use wikimisc::wikibase::{EntityTrait, LocaleString};
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const TEST_ID: &str = "132539691";

    async fn mock_gnd() -> (MockServer, GND) {
        let server = MockServer::start().await;
        let fixture = include_str!("../test_data/fixtures/gnd_132539691.ttl");

        Mock::given(method("GET"))
            .and(path("/gnd/132539691/about/lds.ttl"))
            .respond_with(ResponseTemplate::new(200).set_body_string(fixture))
            .mount(&server)
            .await;

        // try_viaf stub (called via add_the_usual → try_viaf during run())
        Mock::given(method("POST"))
            .and(path("/api/cluster-record"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
            .mount(&server)
            .await;

        // Wikidata lookups return no item
        Mock::given(method("POST"))
            .and(path("/w/api.php"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"batchcomplete":"","query":{"searchinfo":{"totalhits":0},"search":[]}}"#,
            ))
            .mount(&server)
            .await;

        url_override::register("https://d-nb.info", server.uri());
        url_override::register("https://viaf.org", server.uri());
        url_override::register("https://www.wikidata.org", server.uri());

        let gnd = GND::new(TEST_ID).await.unwrap();
        (server, gnd)
    }

    fn cleanup() {
        url_override::unregister("https://d-nb.info");
        url_override::unregister("https://viaf.org");
        url_override::unregister("https://www.wikidata.org");
    }

    fn claims_with_property(meta_item: &MetaItem, property: usize) -> usize {
        meta_item
            .item
            .claims()
            .iter()
            .filter(|claim| claim.property() == format!("P{property}"))
            .count()
    }

    #[tokio::test]
    #[serial]
    async fn test_new() {
        let (_server, _gnd) = mock_gnd().await;
        cleanup();
    }

    #[tokio::test]
    #[serial]
    async fn test_my_property() {
        let (_server, gnd) = mock_gnd().await;
        assert_eq!(gnd.my_property(), P_GND);
        cleanup();
    }

    #[tokio::test]
    #[serial]
    async fn test_my_stated_in() {
        let (_server, gnd) = mock_gnd().await;
        assert_eq!(gnd.my_stated_in(), "Q36578");
        cleanup();
    }

    #[tokio::test]
    #[serial]
    async fn test_primary_language() {
        let (_server, gnd) = mock_gnd().await;
        assert_eq!(gnd.primary_language(), "de");
        cleanup();
    }

    #[tokio::test]
    #[serial]
    async fn test_get_key_url() {
        let (_server, gnd) = mock_gnd().await;
        assert_eq!(gnd.get_key_url(TEST_ID), "https://d-nb.info/gnd/132539691");
        cleanup();
    }

    #[tokio::test]
    #[serial]
    async fn test_my_id() {
        let (_server, gnd) = mock_gnd().await;
        assert_eq!(gnd.my_id(), TEST_ID);
        cleanup();
    }

    /// GND must not be used as a reference for country of citizenship (P27),
    /// since its "country" notion is broader than citizenship, but it should
    /// still be a valid reference for other properties.
    #[tokio::test]
    #[serial]
    async fn test_no_citizenship_reference() {
        let (_server, gnd) = mock_gnd().await;
        assert!(
            gnd.get_ref_for_property(P_COUNTRY_OF_CITIZENSHIP)
                .is_empty()
        );
        assert!(!gnd.get_ref_for_property(P_DATE_OF_BIRTH).is_empty());
        cleanup();
    }

    #[tokio::test]
    #[serial]
    async fn test_transform_label() {
        let (_server, gnd) = mock_gnd().await;
        assert_eq!(gnd.transform_label("Manske, Magnus"), "Magnus Manske");
        assert_eq!(gnd.transform_label("Manske,Magnus"), "Manske,Magnus");
        assert_eq!(gnd.transform_label("Magnus Manske"), "Magnus Manske");
        cleanup();
    }

    #[tokio::test]
    #[serial]
    async fn test_graph_text_is_record_json() {
        let (_server, gnd) = mock_gnd().await;
        let json = gnd.get_graph_text();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["id"], TEST_ID);
        assert_eq!(value["preferred_name"], "Manske, Magnus");
        cleanup();
    }

    /// Name variants whose language tag does not match the primary language
    /// must be skipped entirely: GND records for e.g. Japanese people carry
    /// kanji/katakana variants tagged `ja`/`und-Kana`, which must not become
    /// German labels or aliases (modeled on GND 1089683332 / Q133611399).
    #[tokio::test]
    #[serial]
    async fn test_label_aliases_respect_language_tags() {
        let server = MockServer::start().await;
        let turtle = r#"@prefix gndo: <https://d-nb.info/standards/elementset/gnd#> .
<https://d-nb.info/gnd/1089683332> a gndo:DifferentiatedPerson ;
  gndo:gndIdentifier "1089683332" ;
  gndo:preferredNameForThePerson "Muraishi, Masayuki" ;
  gndo:variantNameForThePerson "Muraishi, M."@de ,
    "村石正行"@ja ,
    "ムライシマサユキ"@und-Kana .
"#;
        Mock::given(method("GET"))
            .and(path("/gnd/1089683332/about/lds.ttl"))
            .respond_with(ResponseTemplate::new(200).set_body_string(turtle))
            .mount(&server)
            .await;
        url_override::register("https://d-nb.info", server.uri());

        let gnd = GND::new("1089683332").await.unwrap();
        let mut meta_item = MetaItem::new();
        gnd.add_label_aliases(&mut meta_item).unwrap();

        assert_eq!(
            *meta_item.item.labels(),
            vec![LocaleString::new("de", "Masayuki Muraishi")]
        );
        assert_eq!(
            *meta_item.item.aliases(),
            vec![LocaleString::new("de", "M. Muraishi")]
        );

        url_override::unregister("https://d-nb.info");
    }

    #[tokio::test]
    #[serial]
    async fn test_redirect_updates_id() {
        let server = MockServer::start().await;
        let fixture = include_str!("../test_data/fixtures/gnd_132539691.ttl");

        Mock::given(method("GET"))
            .and(path("/gnd/999999999/about/lds.ttl"))
            .respond_with(
                ResponseTemplate::new(301)
                    .insert_header("Location", "/gnd/132539691/about/lds.ttl"),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/gnd/132539691/about/lds.ttl"))
            .respond_with(ResponseTemplate::new(200).set_body_string(fixture))
            .mount(&server)
            .await;

        url_override::register("https://d-nb.info", server.uri());
        let gnd = GND::new("999999999").await.unwrap();
        assert_eq!(gnd.my_id(), TEST_ID);
        assert_eq!(gnd.get_key_url(TEST_ID), "https://d-nb.info/gnd/132539691");
        url_override::unregister("https://d-nb.info");
    }

    #[tokio::test]
    #[serial]
    async fn test_run() {
        clear_wikidata_search_cache().await;
        let (_server, gnd) = mock_gnd().await;
        let meta_item = gnd.run().await.unwrap();
        assert_eq!(
            *meta_item.item.labels(),
            vec![LocaleString::new("de", "Magnus Manske")]
        );
        assert_eq!(*meta_item.item.aliases(), Vec::<LocaleString>::new());
        assert_eq!(*meta_item.item.descriptions(), Vec::<LocaleString>::new());
        assert_eq!(claims_with_property(&meta_item, P_GND), 1);
        assert_eq!(claims_with_property(&meta_item, P_INSTANCE_OF), 1);
        assert_eq!(claims_with_property(&meta_item, P_SEX_OR_GENDER), 1);
        assert_eq!(claims_with_property(&meta_item, P_DATE_OF_BIRTH), 1);
        assert_eq!(
            claims_with_property(&meta_item, P_COUNTRY_OF_CITIZENSHIP),
            0
        );
        assert_eq!(claims_with_property(&meta_item, P_VIAF), 1);
        assert!(
            meta_item
                .prop_text
                .iter()
                .any(|id| id.property() == P_ISO_3166_1_ALPHA_2 && id.id() == "DE")
        );
        cleanup();
        clear_wikidata_search_cache().await;
    }

    async fn mock_wikidata_search(server: &MockServer, srsearch: &str, qid: &str) {
        let body = format!(
            r#"{{"batchcomplete":"","query":{{"searchinfo":{{"totalhits":1}},"search":[{{"ns":0,"title":"{qid}","pageid":1,"size":0,"wordcount":0,"snippet":"","timestamp":"2026-01-01T00:00:00Z"}}]}}}}"#
        );
        Mock::given(method("POST"))
            .and(path("/w/api.php"))
            .and(body_string_contains(format!("srsearch={srsearch}&")))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(server)
            .await;
    }

    #[tokio::test]
    #[serial]
    async fn test_run_resolves_links_and_nationality() {
        clear_wikidata_search_cache().await;
        let server = MockServer::start().await;
        let fixture = include_str!("../test_data/fixtures/gnd_132539691.ttl");

        Mock::given(method("GET"))
            .and(path("/gnd/132539691/about/lds.ttl"))
            .respond_with(ResponseTemplate::new(200).set_body_string(fixture))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/cluster-record"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
            .mount(&server)
            .await;
        mock_wikidata_search(&server, "haswbstatement%3A%22P297%3DDE%22", "Q183").await;
        mock_wikidata_search(&server, "haswbstatement%3A%22P227%3D4031483-2%22", "Q365").await;
        mock_wikidata_search(
            &server,
            "haswbstatement%3A%22P227%3D4131826-2%22",
            "Q864503",
        )
        .await;

        url_override::register("https://d-nb.info", server.uri());
        url_override::register("https://viaf.org", server.uri());
        url_override::register("https://www.wikidata.org", server.uri());

        let gnd = GND::new(TEST_ID).await.unwrap();
        let meta_item = gnd.run().await.unwrap();

        let has_claim = |property: usize, qid: &str| {
            meta_item.item.claims().iter().any(|claim| {
                claim.property() == format!("P{property}")
                    && format!("{:?}", claim.main_snak()).contains(qid)
            })
        };
        assert!(has_claim(P_COUNTRY_OF_CITIZENSHIP, "Q183"));
        assert!(has_claim(P_PLACE_OF_BIRTH, "Q365"));
        assert!(has_claim(P_OCCUPATION, "Q864503"));

        cleanup();
        clear_wikidata_search_cache().await;
    }

    #[test]
    fn test_relation_property_mapping() {
        assert_eq!(
            relation_property(gnd::RelationKind::HasChild),
            Some(P_CHILD)
        );
        assert_eq!(
            relation_property(gnd::RelationKind::HasSibling),
            Some(P_SIBLING)
        );
        assert_eq!(
            relation_property(gnd::RelationKind::HasSpouse),
            Some(P_SPOUSE)
        );
        assert_eq!(
            relation_property(gnd::RelationKind::HasTeacher),
            Some(P_STUDENT_OF)
        );
        assert_eq!(
            relation_property(gnd::RelationKind::IsMemberOf),
            Some(P_MEMBER_OF)
        );
        assert_eq!(relation_property(gnd::RelationKind::HasParent), None);
    }

    #[tokio::test]
    async fn test_corporate_statements() {
        let turtle = r#"@prefix gndo: <https://d-nb.info/standards/elementset/gnd#> .
<https://d-nb.info/gnd/1020864-1> a gndo:CorporateBody ;
  gndo:gndIdentifier "1020864-1" ;
  gndo:preferredNameForTheCorporateBody "American Schools of Oriental Research" ;
  gndo:abbreviatedNameForTheCorporateBody "ASOR" ;
  gndo:dateOfEstablishment "1900" ;
  gndo:dateOfTermination "2021" .
"#;
        let gnd = GND {
            record: gnd::Record::from_dnb_turtle(turtle).unwrap(),
        };
        let mut meta_item = MetaItem::new();
        gnd.add_entity(&mut meta_item).await;
        assert_eq!(claims_with_property(&meta_item, P_INCEPTION), 1);
        assert_eq!(claims_with_property(&meta_item, P_DISSOLVED), 1);
        assert_eq!(claims_with_property(&meta_item, P_SHORT_NAME), 1);
    }

    #[tokio::test]
    async fn test_place_statements() {
        let turtle = r#"@prefix gndo: <https://d-nb.info/standards/elementset/gnd#> .
@prefix geo: <http://www.opengis.net/ont/geosparql#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
<https://d-nb.info/gnd/4031483-2> a gndo:PlaceOrGeographicName ;
  gndo:gndIdentifier "4031483-2" ;
  gndo:preferredNameForThePlaceOrGeographicName "Köln" ;
  gndo:abbreviatedNameForThePlaceOrGeographicName "CCAA" ;
  gndo:dateOfEstablishment "1980" ;
  geo:hasGeometry [
    geo:asWKT "Point ( +6.950000 +50.933333 )"^^geo:wktLiteral
  ] .
"#;
        let gnd = GND {
            record: gnd::Record::from_dnb_turtle(turtle).unwrap(),
        };
        let mut meta_item = MetaItem::new();
        gnd.add_entity(&mut meta_item).await;
        assert_eq!(claims_with_property(&meta_item, P_COORDINATE_LOCATION), 1);
        assert_eq!(claims_with_property(&meta_item, P_INCEPTION), 1);
        assert_eq!(claims_with_property(&meta_item, P_SHORT_NAME), 1);
    }

    #[tokio::test]
    async fn test_activity_period() {
        let single = r#"@prefix gndo: <https://d-nb.info/standards/elementset/gnd#> .
<https://d-nb.info/gnd/123> a gndo:DifferentiatedPerson ;
  gndo:gndIdentifier "123" ;
  gndo:preferredNameForThePerson "Test, Person" ;
  gndo:periodOfActivity "1980" .
"#;
        let range = r#"@prefix gndo: <https://d-nb.info/standards/elementset/gnd#> .
<https://d-nb.info/gnd/123> a gndo:DifferentiatedPerson ;
  gndo:gndIdentifier "123" ;
  gndo:preferredNameForThePerson "Test, Person" ;
  gndo:periodOfActivity "1980-2000" .
"#;

        let gnd = GND {
            record: gnd::Record::from_dnb_turtle(single).unwrap(),
        };
        let mut meta_item = MetaItem::new();
        gnd.add_entity(&mut meta_item).await;
        assert_eq!(claims_with_property(&meta_item, P_FLORUIT), 1);

        let gnd = GND {
            record: gnd::Record::from_dnb_turtle(range).unwrap(),
        };
        let mut meta_item = MetaItem::new();
        gnd.add_entity(&mut meta_item).await;
        assert_eq!(claims_with_property(&meta_item, P_WORK_PERIOD_START), 1);
        assert_eq!(claims_with_property(&meta_item, P_WORK_PERIOD_END), 1);
    }
}
