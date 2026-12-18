use crate::agent;
use crate::config::Config;
use crate::throttle::ThrottleProfile;
use anyhow::{bail, Result};

pub fn pause() -> Result<()> {
    let mut cfg = Config::load()?;
    if cfg.paused {
        println!("observer is already paused");
        return Ok(());
    }
    cfg.paused = true;
    cfg.save()?;
    println!("paused observer (queues and offsets preserved)");
    Ok(())
}

pub fn resume() -> Result<()> {
    let mut cfg = Config::load()?;
    let changed = cfg.paused;
    cfg.paused = false;
    if changed {
        cfg.save()?;
    }
    if !agent::is_loaded() {
        agent::start()?;
    } else if changed {
        println!("resumed observer");
    } else {
        println!("observer is already active");
    }
    Ok(())
}

pub fn set_throttle(args: &[String]) -> Result<()> {
    let [name] = args else {
        bail!(
            "usage: khotan-observer throttle <profile> (choose {})",
            ThrottleProfile::names()
        );
    };
    let profile: ThrottleProfile = name.parse().map_err(anyhow::Error::msg)?;
    let mut cfg = Config::load()?;
    if cfg.throttle == profile {
        println!("throttle is already {profile}");
        return Ok(());
    }
    cfg.throttle = profile;
    cfg.save()?;
    println!("throttle set to {profile}");
    Ok(())
}

pub fn set_profile(profile: ThrottleProfile) -> Result<()> {
    let mut cfg = Config::load()?;
    if cfg.throttle != profile {
        cfg.throttle = profile;
        cfg.save()?;
    }
    Ok(())
}
