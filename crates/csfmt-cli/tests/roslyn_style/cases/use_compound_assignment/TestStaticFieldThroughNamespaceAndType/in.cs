namespace NS
{
    public class C
    {
        static int a;

        void M()
        {
            NS.C.a = NS.C.a + 10;
        }
    }
}