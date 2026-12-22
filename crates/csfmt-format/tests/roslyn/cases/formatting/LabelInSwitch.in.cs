class test
{
    public static void Main()
    {
        string target = "t1";
        switch (target)
        {
            case "t1":
        label1:
            goto label1;
            case "t2":
                label2:
                    goto label2;
        }
    }
}