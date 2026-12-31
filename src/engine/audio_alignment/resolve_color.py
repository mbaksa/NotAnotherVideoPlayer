# --- NAVP: Resolve's color management (shared by NAVP's Resolve scripts) ---

# Resolve's names for a camera's log curve and gamut in a clip's Input Color
# Space (DaVinci YRGB Color Managed). They must be written exactly as
# Resolve's menu shows them, and they have changed between versions, so each
# has several spellings, tried in turn. Keys are NAVP's ids (curve, gamut);
# a gamut of None stands for any.
COLOR_SPACES = {
    ("s-log3", "s-gamut3-cine"): ["S-Gamut3.Cine/S-Log3", "Sony S-Gamut3.Cine/S-Log3"],
    ("s-log3", "s-gamut3"): ["S-Gamut3/S-Log3", "Sony S-Gamut3/S-Log3"],
    ("s-log2", None): ["S-Gamut/S-Log2", "Sony S-Gamut/S-Log2", "S-Gamut3/S-Log2"],
    ("v-log", None): ["Panasonic V-Gamut/V-Log", "V-Gamut/V-Log"],
    ("f-log2", "f-gamut-c"): ["FujiFilm F-Log2 C", "Fujifilm F-Log2 C", "FujiFilm F-Gamut C/F-Log2 C"],
    ("f-log2", None): ["FujiFilm F-Log2", "Fujifilm F-Log2", "FujiFilm F-Gamut/F-Log2"],
    ("f-log", None): ["FujiFilm F-Log", "Fujifilm F-Log", "FujiFilm F-Gamut/F-Log"],
    ("log-c3", None): ["ARRI LogC3", "ARRI Wide Gamut 3/LogC3", "ARRI Alexa LogC", "ARRI LogC"],
    ("log-c4", None): ["ARRI LogC4", "ARRI Wide Gamut 4/LogC4"],
    ("canon-log2", None): ["Canon Cinema Gamut/Canon Log 2", "Canon Log 2"],
    ("canon-log3", None): ["Canon Cinema Gamut/Canon Log 3", "Canon Log 3"],
    ("apple-log", None): ["Apple Log", "Apple Wide Gamut/Apple Log"],
    ("n-log", None): ["Nikon N-Log", "N-Gamut/N-Log", "N-Log"],
    ("d-log", None): ["DJI D-Gamut/D-Log", "DJI D-Log", "D-Gamut/D-Log"],
    ("hlg", None): ["Rec.2100 HLG", "Rec.2020 HLG"],
}

MANAGED = ("davinciYRGBColorManaged", "davinciYRGBColorManagedv2")


def color_space_names(curve, gamut):
    """The spellings to try for (curve, gamut), most likely first."""
    return COLOR_SPACES.get((curve, gamut)) or COLOR_SPACES.get((curve, None)) or []


def set_input_color_space(media, curve, gamut):
    """Sets a media pool item's Input Color Space for the camera's curve and
    gamut. Returns the name Resolve took, else None."""
    names = color_space_names(curve, gamut)
    if not media:
        return None
    current = media.GetClipProperty("Input Color Space") or ""
    if current in names:
        return current
    for name in names:
        try:
            if media.SetClipProperty("Input Color Space", name):
                return name
        except Exception:
            pass
    return None


def ask(question):
    """Asks with Resolve's own dialog; True for OK. False when it can't ask."""
    try:
        fusion = resolve.Fusion()  # noqa: F821
        answer = fusion.AskUser("Not Another Video Player", {
            1: {1: "Question", 2: "Text", "Default": question, "ReadOnly": True, "Wrap": True, "Lines": 5},
        })
        return answer is not None
    except Exception:
        return False


ANSWERED = {}


def project_color_managed(project):
    """Whether the project is color managed by DaVinci YRGB; if not, offers
    to make it so (asks first: it changes how every clip of the project
    looks; once a run). ACES projects take Input Transforms instead, left
    alone."""
    if "managed" in ANSWERED:
        return ANSWERED["managed"]
    ANSWERED["managed"] = managed = color_managed_now(project)
    return managed


def color_managed_now(project):
    mode = project.GetSetting("colorScienceMode") or ""
    if mode in MANAGED:
        return True
    if mode.lower().startswith("aces"):
        print("NAVP: the project uses ACES; clips' Input Transforms are left as they are.")
        return False
    question = ("This project isn't color managed, so clips have no Input Color Space.\n\n"
                "Switch it to DaVinci YRGB Color Managed (output Rec.709 Gamma 2.4)? "
                "Clips already graded will look different.")
    if not ask(question):
        print("NAVP: the project isn't color managed (Project Settings > Color Management > "
              "DaVinci YRGB Color Managed); no Input Color Space set.")
        return False
    if not project.SetSetting("colorScienceMode", "davinciYRGBColorManagedv2"):
        project.SetSetting("colorScienceMode", "davinciYRGBColorManaged")
    return (project.GetSetting("colorScienceMode") or "") in MANAGED

# --- end of the shared part ---
