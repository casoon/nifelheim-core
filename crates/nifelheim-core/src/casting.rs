//! Casting of a project (ADR 0007): `casting.json` next to `project.json`, kept
//! apart from the `.onml`. The core joins the casting with the voice library (including the
//! rights check `voice_for_production`) and the model catalog and hands the result to
//! `nifelheim-audiobook`. Findings carry codes and ids, never manuscript text (NFR-08).

use std::collections::{BTreeMap, BTreeSet};

pub use nifelheim_audiobook::{
    Audibility, AutoOutcome, CASTING_FILE, CastPlan, CastSegment, Casting, CastingError, Code,
    Entry, Mode, Note, NoteCode, Pin, Proposal, SourceClass, Stale, Target, UnsupportedStyle,
    VoiceFlavor, VoiceStatus, Voicing, stale_between,
};
use nifelheim_audiobook::{PlanInput, build_plan, load_casting, model_key, save_casting, segments};
use nifelheim_domain::{DirectionSupport, ModelRef, ProjectId, VoiceId};
use nifelheim_engine::{DirectionMatrix, Engine};
use nifelheim_onml::Document;
use nifelheim_project::sha256_hex;

use crate::{
    Core, CoreError,
    voices::{Voice, VoiceKind},
};

fn roles_of(doc: &Document) -> BTreeSet<String> {
    doc.roles.iter().map(|r| r.id.clone()).collect()
}

/// Revision of everything that shapes how a voice sounds: kind, references with transcripts,
/// description. A changed profile therefore makes its segments stale.
fn voice_revision(v: &Voice) -> String {
    let mut parts = vec![format!("{:?}", v.kind)];
    for r in &v.references {
        parts.push(format!(
            "{}:{}",
            r.sha256,
            r.transcript.as_deref().unwrap_or("")
        ));
    }
    if let Some(d) = &v.design {
        parts.push(d.prompt());
    }
    sha256_hex(parts.join("\n").as_bytes())
}

impl<E: Engine + 'static> Core<E> {
    /// Direction capabilities of every cataloged model revision (VTEST-03).
    pub fn direction_matrix(&self) -> DirectionMatrix {
        self.inner
            .registry
            .list()
            .iter()
            .filter_map(|m| Some((m.model_ref().ok()?, &m.capabilities)))
            .fold(DirectionMatrix::new(), |matrix, (model, caps)| {
                matrix.with_model(model, caps)
            })
    }

    /// Direction support of every model revision the casting uses (the default and the role
    /// models) that the catalog knows, keyed by `id@revision`.
    pub(crate) fn supports_of(&self, casting: &Casting) -> BTreeMap<String, DirectionSupport> {
        let matrix = self.direction_matrix();
        casting
            .model
            .iter()
            .chain(
                casting
                    .role_models
                    .values()
                    .filter_map(|r| r.model.as_ref()),
            )
            .filter_map(|m| Some((model_key(m), *matrix.support_for(m)?)))
            .collect()
    }

    /// The casting of a project; a fresh default before the first one was saved.
    pub async fn casting(&self, project: ProjectId) -> Result<Casting, CoreError> {
        let root = self.open_project(project).await?.root;
        let _guard = self.inner.casting_lock.lock().await;
        tokio::task::spawn_blocking(move || load_casting(&root))
            .await
            .map_err(|_| CoreError::InvalidInput("task"))?
            .map(Option::unwrap_or_default)
            .map_err(CoreError::from)
    }

    /// Read-modify-write under the casting lock; written atomically, and only if `f` changed
    /// something.
    pub async fn update_casting<R, F>(
        &self,
        project: ProjectId,
        f: F,
    ) -> Result<(Casting, R), CoreError>
    where
        R: Send + 'static,
        F: FnOnce(&mut Casting) -> Result<R, CoreError> + Send + 'static,
    {
        let root = self.open_project(project).await?.root;
        let _guard = self.inner.casting_lock.lock().await;
        tokio::task::spawn_blocking(move || {
            let before = load_casting(&root)?;
            let mut casting = before.clone().unwrap_or_default();
            let result = f(&mut casting)?;
            if before.as_ref() != Some(&casting) && !(before.is_none() && casting == Casting::new())
            {
                save_casting(&root, &casting)?;
            }
            Ok::<_, CoreError>((casting, result))
        })
        .await
        .map_err(|_| CoreError::InvalidInput("task"))?
    }

    /// Switches single narrator and ensemble. Only the mode changes (VAML-03, BOOK-03).
    pub async fn set_casting_mode(
        &self,
        project: ProjectId,
        mode: Mode,
    ) -> Result<Casting, CoreError> {
        Ok(self
            .update_casting(project, move |c| {
                c.set_mode(mode);
                Ok(())
            })
            .await?
            .0)
    }

    pub async fn set_casting_model(
        &self,
        project: ProjectId,
        model: Option<ModelRef>,
    ) -> Result<Casting, CoreError> {
        Ok(self
            .update_casting(project, move |c| {
                c.set_model(model);
                Ok(())
            })
            .await?
            .0)
    }

    /// Sets or clears (`None`) the model of one role. Only the segments of this role become
    /// stale.
    pub async fn set_casting_role_model(
        &self,
        project: ProjectId,
        role: &str,
        model: Option<ModelRef>,
    ) -> Result<Casting, CoreError> {
        let role = role.to_owned();
        if !nifelheim_onml::is_valid_id(&role) {
            return Err(CoreError::InvalidInput("role id"));
        }
        Ok(self
            .update_casting(project, move |c| {
                c.set_role_model(&role, model);
                Ok(())
            })
            .await?
            .0)
    }

    /// Sets or clears the preset of a role's model.
    pub async fn set_casting_role_preset(
        &self,
        project: ProjectId,
        role: &str,
        preset: Option<String>,
    ) -> Result<Casting, CoreError> {
        let role = role.to_owned();
        if !nifelheim_onml::is_valid_id(&role) {
            return Err(CoreError::InvalidInput("role id"));
        }
        Ok(self
            .update_casting(project, move |c| {
                c.set_role_preset(&role, preset).map_err(CoreError::from)
            })
            .await?
            .0)
    }

    /// Sets or clears (`None`) the sound of `single` or a role at assembly; it overrides the
    /// voice profile field by field (ADR 0027).
    pub async fn set_casting_role_sound(
        &self,
        project: ProjectId,
        target: Target,
        sound: Option<nifelheim_audio::RoleSound>,
    ) -> Result<Casting, CoreError> {
        Ok(self
            .update_casting(project, move |c| {
                c.set_role_sound(&target, sound).map_err(CoreError::from)
            })
            .await?
            .0)
    }

    pub async fn set_casting_unsupported_style(
        &self,
        project: ProjectId,
        policy: UnsupportedStyle,
    ) -> Result<Casting, CoreError> {
        Ok(self
            .update_casting(project, move |c| {
                c.set_unsupported_style(policy);
                Ok(())
            })
            .await?
            .0)
    }

    pub async fn set_casting_voicing(
        &self,
        project: ProjectId,
        class: SourceClass,
        value: Voicing,
    ) -> Result<Casting, CoreError> {
        Ok(self
            .update_casting(project, move |c| {
                let mut a = c.audibility;
                a.set(class, value);
                c.set_audibility(a);
                Ok(())
            })
            .await?
            .0)
    }

    /// *Bearbeiten*: binds `voice` to `target` by hand and fixes it as a revision. The role
    /// must exist in `doc` and the profile in the library; a blocked profile is accepted and
    /// reported by [`Core::check_casting`].
    pub async fn assign_casting_voice(
        &self,
        project: ProjectId,
        doc: &Document,
        target: Target,
        voice: VoiceId,
    ) -> Result<Casting, CoreError> {
        if let Target::Role(r) = &target
            && !roles_of(doc).contains(r)
        {
            return Err(CoreError::InvalidInput("unknown role"));
        }
        self.get_voice(voice).await?;
        Ok(self
            .update_casting(project, move |c| {
                c.set_manual(&target, voice);
                Ok(())
            })
            .await?
            .0)
    }

    /// Removes a binding (and its pin) by hand.
    pub async fn unassign_casting_voice(
        &self,
        project: ProjectId,
        target: Target,
    ) -> Result<Casting, CoreError> {
        Ok(self
            .update_casting(project, move |c| {
                c.clear_manual(&target)
                    .then_some(())
                    .ok_or(CoreError::NotFound("binding"))
            })
            .await?
            .0)
    }

    /// Fixes (`pin`) or releases the binding of `target`.
    pub async fn pin_casting(
        &self,
        project: ProjectId,
        target: Target,
        pin: bool,
    ) -> Result<Casting, CoreError> {
        Ok(self
            .update_casting(project, move |c| {
                if pin {
                    c.pin(&target).map_err(CoreError::from)
                } else {
                    c.unpin(&target)
                        .then_some(())
                        .ok_or(CoreError::NotFound("pin"))
                }
            })
            .await?
            .0)
    }

    /// *Automatik*: applies `proposals` to everything that is not pinned and collects the
    /// unclear in the review list. Pinned assignments change only for targets in `adopt`.
    pub async fn auto_cast(
        &self,
        project: ProjectId,
        doc: &Document,
        proposals: Vec<Proposal>,
        adopt: BTreeSet<Target>,
    ) -> Result<(Casting, AutoOutcome), CoreError> {
        let roles = roles_of(doc);
        self.update_casting(project, move |c| {
            Ok(c.apply_auto(&roles, &proposals, &adopt))
        })
        .await
    }

    /// Status of the bound voices: kind, rights state from `voice_for_production` and a
    /// revision. A voice the library does not have is left out.
    pub(crate) async fn voice_statuses(
        &self,
        ids: BTreeSet<VoiceId>,
    ) -> Result<BTreeMap<VoiceId, VoiceStatus>, CoreError> {
        let mut out = BTreeMap::new();
        for id in ids {
            let voice = match self.get_voice(id).await {
                Ok(v) => v,
                Err(CoreError::NotFound(_)) => continue,
                Err(e) => return Err(e),
            };
            let blocked = match self.inner.voice_rights(id).await {
                Ok(_) => None,
                Err(CoreError::VoiceBlocked(b)) => Some(b.code().to_owned()),
                Err(e) => return Err(e),
            };
            out.insert(
                id,
                VoiceStatus {
                    flavor: match voice.kind {
                        VoiceKind::Clone => VoiceFlavor::Clone,
                        VoiceKind::Design => VoiceFlavor::Design,
                    },
                    blocked,
                    revision: voice_revision(&voice),
                },
            );
        }
        Ok(out)
    }

    /// Evaluates the stored casting against `doc`: roles, voices (rights check), model
    /// capabilities, fallbacks, review hints and fingerprints.
    pub async fn check_casting(
        &self,
        project: ProjectId,
        doc: &Document,
    ) -> Result<CastPlan, CoreError> {
        let casting = self.casting(project).await?;
        let ids: BTreeSet<VoiceId> = casting
            .single_voice
            .iter()
            .chain(casting.voices.values())
            .copied()
            .collect();
        let voices = self.voice_statuses(ids).await?;
        let supports = self.supports_of(&casting);
        Ok(build_plan(&PlanInput {
            doc,
            casting: &casting,
            voices: &voices,
            supports: &supports,
        }))
    }

    /// Deterministic proposals for the targets that have no binding yet: every usable voice
    /// of the library (rights check passed, kind fitting the model if it is known) is a
    /// candidate. One candidate binds in *Automatik*; several or none go to the review list.
    pub async fn suggest_casting(
        &self,
        project: ProjectId,
        doc: &Document,
    ) -> Result<Vec<Proposal>, CoreError> {
        let casting = self.casting(project).await?;
        let supports = self.supports_of(&casting);
        let mut usable: Vec<(VoiceId, VoiceKind)> = Vec::new();
        for v in self.list_voices().await? {
            match self.inner.voice_rights(v.id).await {
                Ok(_) => {}
                Err(CoreError::VoiceBlocked(_)) => continue,
                Err(e) => return Err(e),
            }
            usable.push((v.id, v.kind));
        }
        // A voice fits the model of the role it is proposed for, if that model is known.
        let fitting = |role: Option<&str>| -> Vec<VoiceId> {
            let model = match role {
                Some(r) => casting.model_for(r),
                None => casting.model.as_ref(),
            };
            let support = model.and_then(|m| supports.get(&model_key(m)));
            usable
                .iter()
                .filter(|(_, kind)| {
                    support.is_none_or(|s| match kind {
                        VoiceKind::Clone => s.voice_cloning,
                        VoiceKind::Design => s.voice_design,
                    })
                })
                .map(|(id, _)| *id)
                .collect()
        };
        let targets: Vec<Target> = match casting.mode {
            Mode::SingleNarrator => casting
                .single_voice
                .is_none()
                .then_some(Target::Single)
                .into_iter()
                .collect(),
            Mode::Ensemble => {
                let mut roles: Vec<String> = Vec::new();
                for s in segments(doc) {
                    if !roles.contains(&s.role) && !casting.voices.contains_key(&s.role) {
                        roles.push(s.role);
                    }
                }
                roles.into_iter().map(Target::Role).collect()
            }
        };
        Ok(targets
            .into_iter()
            .map(|target| Proposal {
                voices: match &target {
                    Target::Single => fitting(None),
                    Target::Role(r) => fitting(Some(r)),
                },
                target,
            })
            .collect())
    }
}
