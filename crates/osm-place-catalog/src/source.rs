use crate::place::{Node, Place};
use crate::policy::{Kind, Policy, Tags, has_value, tag};
use anyhow::{Context, Result, ensure};
use geo::Point;
use indexmap::IndexMap;
use osmpbf::{BlobReader, BlobType, Element, ElementReader, RelMemberType, Relation};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    path::Path,
    rc::Rc,
};

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub enum ObjectKind {
    Node,
    Way,
    Relation,
}

pub struct Candidates {
    pub places: Vec<Place>,
    pub boundaries: HashSet<(ObjectKind, i64)>,
}

pub struct Verified {
    kind: Kind,
    name: String,
    entrance: String,
    locality: String,
    hint: String,
    aliases: Vec<String>,
}

pub fn verified(path: &Path) -> Result<IndexMap<i64, Verified>> {
    let mut records = IndexMap::new();
    for (index, line) in fs::read_to_string(path)?.lines().enumerate() {
        let parts: Vec<_> = line.split('\t').collect();
        let [id, kind, name, entrance, locality, hint, aliases] = parts.as_slice() else {
            anyhow::bail!(
                "{}:{}: expected seven TSV fields",
                path.display(),
                index + 1
            );
        };
        let kind = serde_json::from_value(serde_json::Value::String((*kind).to_owned()))
            .with_context(|| {
                format!("{}:{}: unsupported feature kind", path.display(), index + 1)
            })?;
        let id = id
            .parse::<i64>()
            .with_context(|| format!("{}:{}: invalid node ID", path.display(), index + 1))?;
        ensure!(
            !name.is_empty(),
            "{}:{}: empty name",
            path.display(),
            index + 1
        );
        ensure!(
            !records.contains_key(&id),
            "{}:{}: repeated node ID {id}",
            path.display(),
            index + 1
        );
        records.insert(
            id,
            Verified {
                kind,
                name: (*name).to_owned(),
                entrance: (*entrance).to_owned(),
                locality: (*locality).to_owned(),
                hint: (*hint).to_owned(),
                aliases: aliases.split('|').map(str::to_owned).collect(),
            },
        );
    }
    Ok(records)
}

struct Facility {
    tags: Tags,
    kind: Kind,
    outer: BTreeSet<i64>,
    entrances: BTreeSet<i64>,
}

struct Collector<'a> {
    policy: &'a Policy,
    verified: &'a IndexMap<i64, Verified>,
    entrances: HashMap<i64, Node>,
    stations: HashMap<(ObjectKind, i64), Rc<Tags>>,
    station_names: HashSet<String>,
    station_nodes: IndexMap<i64, Node>,
    station_areas: HashMap<i64, Tags>,
    facilities: Vec<Facility>,
    exits: IndexMap<i64, Vec<Place>>,
    candidates: Candidates,
}

impl<'a> Collector<'a> {
    fn new(policy: &'a Policy, verified: &'a IndexMap<i64, Verified>) -> Self {
        Self {
            policy,
            verified,
            entrances: HashMap::new(),
            stations: HashMap::new(),
            station_names: HashSet::new(),
            station_nodes: IndexMap::new(),
            station_areas: HashMap::new(),
            facilities: Vec::new(),
            exits: IndexMap::new(),
            candidates: Candidates {
                places: Vec::new(),
                boundaries: HashSet::new(),
            },
        }
    }

    fn track_station(&mut self, kind: ObjectKind, id: i64, tags: Rc<Tags>) {
        let name = self.policy.station_name(self.policy.name(&tags));
        if !name.is_empty() {
            self.station_names.insert(
                name.strip_suffix(&self.policy.stations.name_suffix)
                    .unwrap_or(&name)
                    .to_owned(),
            );
        }
        self.stations.insert((kind, id), tags);
    }

    fn node(&mut self, id: i64, tags: Tags, lon: i32, lat: i32) {
        let lon = f64::from(lon) / 10_000_000.0;
        let lat = f64::from(lat) / 10_000_000.0;
        if !(-180.0..=180.0).contains(&lon) || !(-90.0..=90.0).contains(&lat) {
            return;
        }
        let policy = self.policy;
        let node = Node {
            id,
            tags: Rc::new(tags),
            location: Point::new(lon, lat),
        };
        let tags = &node.tags;
        if self.verified.contains_key(&id)
            || (policy.entrance(tags) && policy.accessible(tags, true) && policy.ground(tags))
        {
            self.entrances.insert(id, node.clone());
        }
        if policy.station(tags) {
            self.track_station(ObjectKind::Node, id, tags.clone());
            self.station_nodes.insert(id, node);
        } else {
            let place = if policy.facility_kind(tags) == Some(Kind::Facility) {
                policy.facility_point(&node)
            } else if matches!(tag(tags, "tourism"), "artwork" | "viewpoint")
                || !tag(tags, "historic").is_empty()
            {
                policy.landmark(&node)
            } else {
                None
            };
            self.candidates.places.extend(place);
        }
    }

    fn way(&mut self, way: osmpbf::Way<'_>, tags: Tags) {
        if tag(&tags, "boundary") == "administrative"
            && let Some(first) = way.refs().next()
            && Some(first) == way.refs().last()
        {
            self.candidates
                .boundaries
                .insert((ObjectKind::Way, way.id()));
        }
        if let Some(kind) = self.policy.facility_kind(&tags)
            && let Some(first) = way.refs().next()
            && Some(first) == way.refs().last()
        {
            let gates = way
                .refs()
                .filter(|id| self.entrances.contains_key(id))
                .collect::<BTreeSet<_>>();
            self.candidates.places.extend(gates.iter().filter_map(|id| {
                self.policy
                    .facility_entrance(&tags, &self.entrances[id], kind)
            }));
        }
        if self.policy.station(&tags) {
            self.track_station(ObjectKind::Way, way.id(), Rc::new(tags));
        }
    }

    fn relation(&mut self, relation: Relation<'_>, tags: Tags) -> Result<()> {
        if tag(&tags, "boundary") == "administrative" {
            self.candidates
                .boundaries
                .insert((ObjectKind::Relation, relation.id()));
        }
        if tag(&tags, "public_transport") == "stop_area" {
            self.stop_area(relation, tags)?;
        } else if matches!(tag(&tags, "type"), "multipolygon" | "site")
            && let Some(kind) = self.policy.facility_kind(&tags)
        {
            let mut outer = BTreeSet::new();
            let mut entrances = BTreeSet::new();
            for member in relation.members() {
                match (&member.member_type, member.role()?) {
                    (RelMemberType::Way, "outer") => {
                        outer.insert(member.member_id);
                    }
                    (RelMemberType::Node, "entrance")
                        if self.entrances.contains_key(&member.member_id) =>
                    {
                        entrances.insert(member.member_id);
                    }
                    _ => {}
                }
            }
            self.facilities.push(Facility {
                tags,
                kind,
                outer,
                entrances,
            });
        }
        Ok(())
    }

    fn stop_area(&mut self, relation: Relation<'_>, tags: Tags) -> Result<()> {
        if !self.policy.accessible(&tags, false) {
            return Ok(());
        }
        let (name, line) = self.policy.area_name(&tags);
        if name.is_empty() {
            return Ok(());
        }
        let station = relation
            .members()
            .filter_map(|member| {
                let kind = match member.member_type {
                    RelMemberType::Way => ObjectKind::Way,
                    RelMemberType::Node => ObjectKind::Node,
                    RelMemberType::Relation => return None,
                };
                self.stations.get(&(kind, member.member_id))
            })
            .find(|station| self.policy.station_name(self.policy.name(station)) == name);
        if let Some(station) = station {
            let (locality, mapped) = self.policy.rail_locality(&tags, station, &line);
            for member in relation.members() {
                if member.member_type == RelMemberType::Node
                    && has_value(&self.policy.stations.entrance_roles, member.role()?)
                    && let Some(node) = self.entrances.get(&member.member_id)
                    && let Some(label) =
                        self.policy
                            .exit_label(&node.tags, &name, &self.station_names)
                {
                    let aliases = self.policy.aliases(&[station, &tags], &[&name, &label]);
                    let mut place = Place::new(
                        Kind::Exit,
                        node,
                        name.clone(),
                        label,
                        locality.clone(),
                        aliases,
                    );
                    place.mapped_address = mapped;
                    self.exits.entry(node.id).or_default().push(place);
                }
            }
        }
        for member in relation
            .members()
            .filter(|member| member.member_type == RelMemberType::Node)
        {
            if let Some(node) = self.station_nodes.get(&member.member_id)
                && self.policy.station_name(self.policy.name(&node.tags)) == name
                && self.station_areas.get(&node.id).is_none_or(|prior| {
                    prior.is_empty()
                        || (!tag(&tags, "operator").is_empty() && tag(prior, "operator").is_empty())
                })
            {
                self.station_areas.insert(node.id, tags.clone());
            }
        }
        Ok(())
    }

    fn finish(mut self, source: &Path) -> Result<Candidates> {
        let outer = self
            .facilities
            .iter()
            .flat_map(|facility| facility.outer.iter().copied())
            .collect::<HashSet<_>>();
        let mut linked = HashMap::new();
        if !outer.is_empty() {
            ElementReader::from_path(source)?.for_each(|element| {
                if let Element::Way(way) = element
                    && outer.contains(&way.id())
                {
                    let gates = way
                        .refs()
                        .filter(|id| self.entrances.contains_key(id))
                        .collect::<Vec<_>>();
                    linked.insert(way.id(), gates);
                }
            })?;
        }
        for facility in self.facilities {
            let mut gates = facility.entrances;
            gates.extend(
                facility
                    .outer
                    .iter()
                    .filter_map(|way| linked.get(way))
                    .flatten()
                    .copied(),
            );
            self.candidates.places.extend(gates.iter().filter_map(|id| {
                self.policy
                    .facility_entrance(&facility.tags, &self.entrances[id], facility.kind)
            }));
        }
        let empty = Tags::new();
        self.candidates
            .places
            .extend(self.station_nodes.values().filter_map(|node| {
                let area = self.station_areas.get(&node.id).unwrap_or(&empty);
                self.policy.station_point(node, area)
            }));
        for candidates in self.exits.values() {
            if let Some(first) = candidates.first()
                && candidates
                    .iter()
                    .all(|place| place.name == first.name && place.entrance == first.entrance)
                && let Some(best) = candidates
                    .iter()
                    .rev()
                    .max_by(|left, right| left.richness(right))
            {
                self.candidates.places.push(best.clone());
            }
        }
        for (id, record) in self.verified {
            let node = self
                .entrances
                .get(id)
                .with_context(|| format!("missing verified OSM node {id}"))?;
            self.candidates.places.push(record.place(
                self.policy,
                node,
                &self.candidates.places,
            )?);
        }
        Ok(self.candidates)
    }
}

impl Verified {
    fn place(&self, policy: &Policy, node: &Node, places: &[Place]) -> Result<Place> {
        if self.kind == Kind::Exit {
            ensure!(
                places.iter().any(|place| place.node.id == node.id
                    && place.name == self.name
                    && place.entrance == self.entrance),
                "missing explicit station exit relationship for OSM node {}",
                node.id
            );
        } else {
            let mut mapped = policy.name(&node.tags);
            if mapped.is_empty() && tag(&node.tags, "entrance") == "main" {
                mapped.clone_from(&policy.facilities.main_entrance_label);
            }
            let expected = if self.kind == Kind::NamedExit {
                policy
                    .facilities
                    .verified_exit_suffix
                    .replace(&self.entrance, "")
                    .into_owned()
            } else if self.entrance.is_empty() {
                self.name.clone()
            } else {
                self.entrance.clone()
            };
            ensure!(
                mapped == expected
                    && policy.accessible(&node.tags, true)
                    && policy.ground(&node.tags),
                "unexpected gate name or access for OSM node {}",
                node.id
            );
        }
        let kind = if self.kind == Kind::NamedExit {
            Kind::Exit
        } else {
            self.kind
        };
        let mut place = Place::new(
            kind,
            node,
            self.name.clone(),
            self.entrance.clone(),
            self.locality.clone(),
            self.aliases.clone(),
        );
        place.hint.clone_from(&self.hint);
        Ok(place)
    }
}

fn relevant_tags<'a>(
    tags: impl Iterator<Item = (&'a str, &'a str)> + Clone,
    names: &[String],
) -> Option<Tags> {
    tags.clone()
        .any(|(key, _)| {
            matches!(
                key,
                "railway" | "entrance" | "barrier" | "type" | "boundary"
            ) || has_value(names, key)
        })
        .then(|| {
            tags.map(|(key, value)| (key.to_owned(), value.to_owned()))
                .collect()
        })
}

pub fn collect(
    source: &Path,
    policy: &Policy,
    verified: &IndexMap<i64, Verified>,
) -> Result<Candidates> {
    let first = BlobReader::from_path(source)?
        .next()
        .context("empty OSM PBF")??;
    ensure!(
        first.get_type() == BlobType::OsmHeader,
        "missing OSM PBF header"
    );
    check_header(&first.to_headerblock()?)?;
    let mut collector = Collector::new(policy, verified);
    let mut result = Ok(());
    let mut names = policy.names.clone();
    names.extend_from_slice(&policy.boundary_names);
    ElementReader::from_path(source)?.for_each(|element| {
        if result.is_err() {
            return;
        }
        match element {
            Element::Node(node) => {
                if let Some(tags) = relevant_tags(node.tags(), &names) {
                    collector.node(node.id(), tags, node.decimicro_lon(), node.decimicro_lat());
                }
            }
            Element::DenseNode(node) => {
                if let Some(tags) = relevant_tags(node.tags(), &names) {
                    collector.node(node.id(), tags, node.decimicro_lon(), node.decimicro_lat());
                }
            }
            Element::Way(way) => {
                if let Some(tags) = relevant_tags(way.tags(), &names) {
                    collector.way(way, tags);
                }
            }
            Element::Relation(relation) => {
                if let Some(tags) = relevant_tags(relation.tags(), &names) {
                    result = collector.relation(relation, tags);
                }
            }
        }
    })?;
    result?;
    collector.finish(source)
}

fn check_header(header: &osmpbf::HeaderBlock) -> Result<()> {
    for feature in header.required_features() {
        ensure!(
            matches!(
                feature.as_str(),
                "OsmSchema-V0.6" | "DenseNodes" | "LocationsOnWays"
            ),
            "unsupported OSM PBF feature {feature}"
        );
    }
    Ok(())
}
