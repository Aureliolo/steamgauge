@{
  Severity            = @('Error', 'Warning', 'Information')
  IncludeDefaultRules = $true
  # Every rule not excluded here is on. The DSC rules are off since no script is a DSC resource.
  # PSUseConstrainedLanguageMode is off since file-holders.ps1 and setup-window-upgrade.ps1 call
  # Win32 through Add-Type by design.
  ExcludeRules        = @(
    'PSDSCDscExamplesPresent'
    'PSDSCDscTestsPresent'
    'PSDSCReturnCorrectTypesForDSCFunctions'
    'PSDSCStandardDSCFunctionsInResource'
    'PSDSCUseIdenticalMandatoryParametersForDSC'
    'PSDSCUseIdenticalParametersForDSC'
    'PSDSCUseVerboseMessageInDSCResource'
    'PSUseConstrainedLanguageMode'
  )
  Rules               = @{
    PSAlignAssignmentStatement                = @{ Enable = $true; CheckHashtable = $true }
    PSAvoidExclaimOperator                    = @{ Enable = $true }
    PSAvoidLongLines                          = @{ Enable = $true; MaximumLineLength = 100 }
    PSAvoidSemicolonsAsLineTerminators        = @{ Enable = $true }
    PSAvoidTrailingWhitespace                 = @{ Enable = $true }
    PSAvoidUsingDoubleQuotesForConstantString = @{ Enable = $true }
    PSPlaceCloseBrace                         = @{
      Enable            = $true
      NoEmptyLineBefore = $true
      NewLineAfter      = $false
    }
    PSPlaceOpenBrace                          = @{ Enable = $true }
    PSProvideCommentHelp                      = @{ Enable = $true }
    PSUseBOMForUnicodeEncodedFile             = @{ Enable = $true }
    # install-check.sh runs the scripts with Windows PowerShell, which every Windows ships.
    PSUseCompatibleCmdlets                    = @{
      Compatibility = @('desktop-5.1.14393.206-windows')
    }
    PSUseCompatibleCommands                   = @{
      Enable         = $true
      TargetProfiles = @('win-48_x64_10.0.17763.0_5.1.17763.316_x64_4.0.30319.42000_framework')
    }
    PSUseCompatibleSyntax                     = @{ Enable = $true; TargetVersions = @('5.1') }
    PSUseCompatibleTypes                      = @{
      Enable         = $true
      TargetProfiles = @('win-48_x64_10.0.17763.0_5.1.17763.316_x64_4.0.30319.42000_framework')
      # Loaded by the Add-Type -AssemblyName line above their use, which the profile cannot see.
      IgnoreTypes    = @(
        'System.Windows.Automation.AutomationElement'
        'System.Windows.Automation.TreeScope'
        'System.Windows.Automation.Condition'
      )
    }
    PSUseConsistentIndentation                = @{
      Enable          = $true
      Kind            = 'space'
      IndentationSize = 2
    }
    PSUseConsistentParametersKind             = @{ Enable = $true; ParametersKind = 'ParamBlock' }
    PSUseConsistentWhitespace                 = @{
      Enable                                  = $true
      CheckPipe                               = $true
      CheckOperator                           = $true
      CheckSeparator                          = $true
      CheckInnerBrace                         = $true
      CheckOpenBrace                          = $true
      CheckOpenParen                          = $true
      CheckParameter                          = $true
      # The alignment rule pads those operators with extra spaces, so the two rules agree.
      IgnoreAssignmentOperatorInsideHashTable = $true
    }
    PSUseCorrectCasing                        = @{ Enable = $true }
  }
}
