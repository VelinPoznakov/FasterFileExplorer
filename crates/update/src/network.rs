//! What the current internet connection costs.
use windows::Networking::Connectivity::{NetworkCostType, NetworkInformation};

/// The user pays by volume or has set the connection to "metered". When Windows does not know, it is taken for unmetered,
/// as Windows itself does. May take a while: not for the thread of the window.
pub fn is_metered() -> bool {
    let cost =
        NetworkInformation::GetInternetConnectionProfile().and_then(|p| p.GetConnectionCost());
    let Ok(cost) = cost else {
        return false;
    };
    let by_volume = cost
        .NetworkCostType()
        .is_ok_and(|t| t == NetworkCostType::Fixed || t == NetworkCostType::Variable);
    by_volume || cost.Roaming().unwrap_or(false) || cost.OverDataLimit().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    #[test]
    fn answers_without_a_window_or_com() {
        // The answer depends on the PC; it must only not fail or hang.
        let _ = super::is_metered();
    }
}
