//! The checks a form makes before it sends anything.

use canaveral_sdk::types::{
    HostRoleV1, Id, Node, NodeBudgets, NodeDefaults, NodeDefaultsPatch, NodePatch, NodeRoles,
    ResourceAmounts,
};

use super::{
    errors::{self, Wording},
    format,
};

/// The words of a list that a person typed, separated by commas or spaces.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|character: char| character == ',' || character.is_whitespace())
        .filter(|word| !word.is_empty())
}

/// Node roles that a person typed, such as "control, vm, container": the
/// word `control` and host roles. As the command line tool does, a role that
/// the API does not define is refused, and each host role is kept once, in the
/// API's order. Nothing typed is no role at all.
pub fn roles(text: &str) -> Result<NodeRoles, Wording> {
    let mut roles = NodeRoles {
        control: false,
        host: Vec::new(),
    };
    for word in words(text) {
        let word = word.to_ascii_lowercase();
        if word == "control" {
            roles.control = true;
            continue;
        }
        match HostRoleV1::from(word.as_str()) {
            HostRoleV1::Unknown(_) => return Err(errors::ROLES_INVALID),
            role => roles.host.push(role),
        }
    }
    roles.host.sort();
    roles.host.dedup();
    Ok(roles)
}

/// Roles as a person types them, which [`roles`] reads back.
pub fn roles_entry(roles: &NodeRoles) -> String {
    roles
        .control
        .then_some("control")
        .into_iter()
        .chain(roles.host.iter().map(HostRoleV1::as_str))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The four fields of a resource amount, in their keyboard order.
pub const AMOUNT_FIELDS: [(&str, &str); 4] = [
    ("cpu", super::text::cluster::CPU),
    ("memory", super::text::cluster::MEMORY),
    ("disk", super::text::cluster::DISK),
    ("gpu-memory", super::text::cluster::GPU_MEMORY),
];

/// Resource amounts as a person types them, preserving every byte.
pub fn amounts_entry(amounts: &ResourceAmounts) -> [String; 4] {
    let size = |bytes| {
        if bytes == 0 {
            "0".into()
        } else {
            format::exact_bytes(bytes)
        }
    };
    [
        format::exact_cpus(amounts.cpu_millicores),
        size(amounts.memory_bytes),
        size(amounts.disk_bytes),
        size(amounts.gpu_memory_bytes),
    ]
}

/// A node's new mesh public key and endpoints. The command line tool needs
/// the key and takes any number of endpoints; the API checks the rest.
pub fn identity(mesh_public_key: &str, endpoints: &str) -> Result<(String, Vec<String>), Wording> {
    let key = mesh_public_key.trim();
    if key.is_empty() {
        return Err(errors::MESH_KEY_MISSING.at(0));
    }
    Ok((
        key.to_owned(),
        words(endpoints).map(str::to_owned).collect(),
    ))
}

/// The lifetime of a join token in seconds, or `None` for the installation's
/// default. The command line tool takes a 32-bit number.
pub fn lifetime(text: &str) -> Result<Option<u32>, Wording> {
    match text.trim() {
        "" => Ok(None),
        text if text.bytes().all(|byte| byte.is_ascii_digit()) => {
            text.parse().map(Some).map_err(|_| errors::LIFETIME_INVALID)
        }
        _ => Err(errors::LIFETIME_INVALID),
    }
}

/// An optional name, without the spaces around it.
pub fn optional_name(text: &str) -> Option<String> {
    Some(text.trim())
        .filter(|name| !name.is_empty())
        .map(Into::into)
}

/// What the budget fields hold: the permanent and ephemeral budgets and the
/// headroom, as [`placement_amounts`] reads them.
pub struct BudgetForm<'a> {
    permanent: [&'a str; 4],
    ephemeral: [&'a str; 4],
    headroom: [&'a str; 4],
}

impl<'a> BudgetForm<'a> {
    pub fn from_fields(fields: &'a [String]) -> Result<Self, Wording> {
        let (groups, remainder) = fields.as_chunks::<4>();
        let ([permanent, ephemeral, headroom], []) = (groups, remainder) else {
            return Err(errors::NOT_LOADED);
        };
        Ok(Self {
            permanent: permanent.each_ref().map(String::as_str),
            ephemeral: ephemeral.each_ref().map(String::as_str),
            headroom: headroom.each_ref().map(String::as_str),
        })
    }
}

const BUDGET_HEADINGS: [&str; 3] = [
    super::text::nodes::PERMANENT,
    super::text::nodes::EPHEMERAL,
    super::text::nodes::HEADROOM,
];

pub fn budget_entries(
    budgets: &NodeBudgets,
) -> impl Iterator<Item = (&'static str, &'static str, &'static str, String)> {
    BUDGET_HEADINGS
        .into_iter()
        .zip([&budgets.permanent, &budgets.ephemeral, &budgets.headroom].map(amounts_entry))
        .flat_map(|(group, amounts)| {
            AMOUNT_FIELDS
                .into_iter()
                .zip(amounts)
                .map(move |((id, label), value)| (group, id, label, value))
        })
}

/// The budgets typed into `form`, with the failover reserve and the volume
/// budget of `current`, which the form does not show.
pub(super) fn budgets(
    current: &NodeBudgets,
    form: &BudgetForm<'_>,
) -> Result<NodeBudgets, Wording> {
    Ok(NodeBudgets {
        permanent: budget_amounts("permanent work", form.permanent)?,
        ephemeral: budget_amounts("temporary work", form.ephemeral)
            .map_err(|error| error.after(4))?,
        headroom: budget_amounts("headroom", form.headroom).map_err(|error| error.after(8))?,
        failover_reserve: current.failover_reserve.clone(),
        volume_bytes: current.volume_bytes,
    })
}

/// An edit of `node`: only what the person changed, as the command line tool
/// sends only what it is given. An edit that changes nothing is refused.
pub fn node_edit(
    node: &Node,
    name: &str,
    roles: &str,
    form: &BudgetForm<'_>,
) -> Result<NodePatch, Wording> {
    let name = self::name(name).map_err(|error| error.at(0))?;
    let roles = self::roles(roles).map_err(|error| error.at(1))?;
    let current = &node.cluster;
    let budgets = budgets(&current.budgets, form).map_err(|error| error.after(2))?;
    let patch = NodePatch {
        name: (name != node.name).then_some(name),
        roles: (roles != current.roles).then_some(roles),
        budgets: (budgets != current.budgets).then_some(budgets),
        tenancy: None,
    };
    if patch.name.is_none() && patch.roles.is_none() && patch.budgets.is_none() {
        return Err(errors::NOTHING_CHANGED);
    }
    Ok(patch)
}

fn budget_amounts(group: &str, values: [&str; 4]) -> Result<ResourceAmounts, Wording> {
    placement_amounts(values).map_err(|mut wording| {
        let field =
            ["CPU count", "memory", "disk", "GPU memory"][wording.field.expect("amount field")];
        let example = if wording.field == Some(0) {
            "as a number, such as 2 or 0.5"
        } else {
            "as a size, such as 8 GB"
        };
        wording.what = format!("Type the {field} for {group} {example}.").into();
        wording.then = "".into();
        wording
    })
}

/// New defaults for joining nodes. The API takes the roles and budgets
/// whole.
pub fn defaults_patch(
    current: &NodeDefaults,
    roles: &str,
    form: &BudgetForm<'_>,
) -> Result<NodeDefaultsPatch, Wording> {
    Ok(NodeDefaultsPatch {
        roles: self::roles(roles).map_err(|error| error.at(0))?,
        budgets: budgets(&current.budgets, form).map_err(|error| error.after(1))?,
    })
}

/// Optional roles: `None` when nothing is typed.
pub fn optional_roles(text: &str) -> Result<Option<NodeRoles>, Wording> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    roles(text).map(Some)
}

/// The bucket a placement query asks about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bucket {
    Permanent,
    Ephemeral,
}

/// A placement query, ready to send.
#[derive(Clone, Debug, PartialEq)]
pub struct PlacementQuery {
    pub architecture: String,
    pub role: HostRoleV1,
    pub bucket: Bucket,
    pub amounts: ResourceAmounts,
    pub organisation: Option<Id>,
    pub failover: bool,
    pub required_node: Option<Id>,
}

/// The amounts of a placement query as a person types them, one field each:
/// CPU millicores, memory, disk and GPU memory.
pub fn placement_amounts(
    [cpu, memory, disk, gpu_memory]: [&str; 4],
) -> Result<ResourceAmounts, Wording> {
    Ok(ResourceAmounts {
        cpu_millicores: amount_at(0, cpu)?,
        memory_bytes: amount_at(1, memory)?,
        disk_bytes: amount_at(2, disk)?,
        gpu_memory_bytes: amount_at(3, gpu_memory)?,
    })
}

pub fn amount_at(index: usize, value: &str) -> Result<u64, Wording> {
    if index == 0 {
        return format::parse_cpus(value).ok_or(errors::CPU_INVALID.at(index));
    }
    let field = ["Memory", "Disk", "GPU memory"][index - 1];
    format::parse_bytes(value).ok_or_else(|| errors::invalid_amount(field).at(index))
}

/// The account ID that a person typed, as `canaveral login` reads it.
pub fn account_id(text: &str) -> Result<Id, Wording> {
    Id::parse_str(text.trim()).map_err(|_| errors::ACCOUNT_ID_INVALID)
}

/// A name for something, such as an account or an organisation, without the
/// spaces around it. The API checks the rest.
pub fn name(text: &str) -> Result<String, Wording> {
    match text.trim() {
        "" => Err(errors::NAME_MISSING),
        name => Ok(name.to_owned()),
    }
}

/// What a new account needs besides its setup credential: a name, and the same
/// password twice.
pub fn new_account(display_name: &str, password: &str, repeated: &str) -> Result<(), Wording> {
    if display_name.trim().is_empty() {
        return Err(errors::DISPLAY_NAME_MISSING);
    }
    if password.is_empty() {
        return Err(errors::PASSWORD_MISSING);
    }
    if password != repeated {
        return Err(errors::PASSWORDS_DIFFER);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_id_is_a_uuid() {
        let id = "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5";
        assert_eq!(account_id(&format!(" {id}\n")).unwrap().to_string(), id);
        for text in ["", "ada", "0b7d6c1e-3f2a"] {
            assert_eq!(account_id(text), Err(errors::ACCOUNT_ID_INVALID));
        }
    }

    #[test]
    fn a_name_is_trimmed_and_not_empty() {
        assert_eq!(name("  Example Lab \n"), Ok("Example Lab".into()));
        assert_eq!(name(" \t"), Err(errors::NAME_MISSING));
    }

    #[test]
    fn a_new_account_needs_a_name_and_the_same_password_twice() {
        assert_eq!(new_account("Ada", "secret", "secret"), Ok(()));
        assert_eq!(
            new_account(" ", "secret", "secret"),
            Err(errors::DISPLAY_NAME_MISSING)
        );
        assert_eq!(new_account("Ada", "", ""), Err(errors::PASSWORD_MISSING));
        assert_eq!(
            new_account("Ada", "secret", "secrets"),
            Err(errors::PASSWORDS_DIFFER)
        );
    }

    #[test]
    fn roles_are_known_kept_once_and_in_order() {
        let roles = roles(" Container, control vm,container ").unwrap();
        assert!(roles.control);
        assert_eq!(roles.host, [HostRoleV1::Vm, HostRoleV1::Container]);
        assert_eq!(roles_entry(&roles), "control, vm, container");
        assert_eq!(super::roles(&roles_entry(&roles)), Ok(roles));
        let none = super::roles("").unwrap();
        assert!(!none.control && none.host.is_empty());
        assert_eq!(super::roles("vm, gpu"), Err(errors::ROLES_INVALID));
        assert_eq!(optional_roles("  "), Ok(None));
    }

    #[test]
    fn each_amount_field_round_trips_exactly() {
        let amounts = ResourceAmounts {
            cpu_millicores: 1703,
            memory_bytes: (8 << 30) + 1,
            disk_bytes: format::MAX_AMOUNT,
            gpu_memory_bytes: 4097,
        };
        let entry = amounts_entry(&amounts);
        assert_eq!(
            placement_amounts(entry.each_ref().map(String::as_str)),
            Ok(amounts)
        );
    }

    #[test]
    fn the_small_fields_check_what_the_tool_checks() {
        assert_eq!(
            identity(" key ", "10.0.0.1:7000, 10.0.0.2:7000"),
            Ok((
                "key".into(),
                vec!["10.0.0.1:7000".into(), "10.0.0.2:7000".into()]
            ))
        );
        assert_eq!(identity(" ", "x"), Err(errors::MESH_KEY_MISSING));
        assert_eq!(lifetime(""), Ok(None));
        assert_eq!(lifetime(" 3600 "), Ok(Some(3600)));
        for text in ["-1", "1h", "4294967296"] {
            assert_eq!(lifetime(text), Err(errors::LIFETIME_INVALID), "{text}");
        }
        assert_eq!(optional_name("  "), None);
        assert_eq!(optional_name(" Rack 1 "), Some("Rack 1".into()));
    }

    #[test]
    fn the_amounts_of_a_placement_query_are_checked() {
        let read = placement_amounts(["2", "4 GB", "20 GiB", "0"]).unwrap();
        assert_eq!(
            (read.cpu_millicores, read.memory_bytes, read.disk_bytes),
            (2000, 4 << 30, 20 << 30)
        );
        for (wrong, wording) in [
            (["2 CPUs", "0", "0", "0"], errors::CPU_INVALID),
            (["1", "4 G", "0", "0"], errors::invalid_amount("Memory")),
            (["1", "0", "0", ""], errors::invalid_amount("GPU memory")),
        ] {
            assert_eq!(placement_amounts(wrong), Err(wording));
        }
    }
}
