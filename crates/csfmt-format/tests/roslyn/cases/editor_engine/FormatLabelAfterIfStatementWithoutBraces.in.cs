class Test
{
    static void Test()
    {
        Test();

    label1:
        Test();
        if (true)
            Test();

            label2:
        Test();

    label3:
        if (true)
        {
            Test();
        }

    label4:
        Test();
    }
}