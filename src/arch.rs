// SPDX-License-Identifier: MIT

//! CPU architectures a dev box can have.
//!
//! Only x86_64 exists today. Everything that differs per architecture is
//! looked up here so that s390x or ppc64le can be added in one place.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arch {
    X86_64,
}

impl Arch {
    /// The name Fedora uses in release metadata and image file names.
    pub fn fedora(self) -> &'static str {
        match self {
            Arch::X86_64 => "x86_64",
        }
    }

    /// The name the IBM Cloud VPC API uses.
    pub fn ibm(self) -> &'static str {
        match self {
            Arch::X86_64 => "amd64",
        }
    }

    /// The catch-all operating system that custom images are imported as,
    /// since Fedora Cloud is not in IBM's catalog.
    pub fn ibm_os(self) -> &'static str {
        match self {
            Arch::X86_64 => "generic-operating-system-amd64",
        }
    }

    pub fn default_profile(self) -> &'static str {
        match self {
            Arch::X86_64 => "hx4da-16x64",
        }
    }
}
